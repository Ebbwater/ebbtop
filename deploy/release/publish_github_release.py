#!/usr/bin/env python3
"""Publish a GitHub release draft-first, verifying every asset's bytes first.

Sequence, and why it is this sequence:

  1. resolve the release for the tag: absent / a draft / published.
  2. draft: prove we own it (the body carries a release marker). Then validate
     the BYTES of every asset already in it against the local manifest. A file
     the release does not define refuses. A file whose bytes differ refuses.
     Only after that may a missing member be uploaded, that is the single
     recovery the release contract allows.
  3. upload the missing members, then read every asset BACK through the
     authenticated asset endpoint and compare sha256 with the manifest. This is
     the gate: an asset is never publicly visible until its bytes round-tripped.
  4. publish (PATCH draft=false), one call. There is no overwrite path and
     no deletion path.
  5. verify the public downloads (unauthenticated URLs) and emit a run-bound
     receipt.

A rerun against a published release is an idempotent no-op when every asset
matches the manifest, and a refusal when any byte differs. The only writes this
file can make are "create a draft", "upload an asset to that draft", and "flip
the draft to published", the write set is closed, and `WRITE_METHODS` below is
where that is enforced.

Every GitHub call goes through `Gh`, which shells out to `gh api`, and every
public download goes through `fetch_public`, which shells out to `curl`. The
rehearsal substitutes recording fakes for both, so the call sequence, and the
absence of any call that must never happen, is asserted, not assumed.

Usage:
  publish_github_release.py --repo R --tag v0.5.0 --commit SHA
      --asset-dir dist/release --manifest release-manifest.json
      [--draft-only] [--receipt-out receipt.json] [--gh gh] [--curl curl]
      [--run-id N] [--run-attempt N]
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import re
import subprocess
import sys
import urllib.parse
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))

import required_assets as contract  # noqa: E402

RECEIPT_SCHEMA = "ebbtop.release.receipt/1"
# The closed write set. Every mutating call this module can make is one of
# these three, and the choice is structural rather than a convention: a reviewer
# (or a test) can read this tuple and know there is no overwrite and no
# delete path anywhere in the publisher.
UPLOAD_BASE = "https://uploads.github.com"
WRITE_METHODS = ("create-draft", "upload-asset", "publish-draft")
MARKER_PREFIX = "ebbtop-release"
MARKER_RE = re.compile(
    r"<!--\s*" + MARKER_PREFIX + r"\s+tag=(\S+)\s+commit=([0-9a-f]{7,40})\s*-->"
)
REFUSED = 2


class PublishRefused(Exception):
    """A named refusal; the release is left exactly as it was found."""

    def __init__(self, reason: str, detail: str = "") -> None:
        super().__init__(reason)
        self.reason = reason
        self.detail = detail


def marker(tag: str, commit: str) -> str:
    return f"<!-- {MARKER_PREFIX} tag={tag} commit={commit} -->"


def read_marker(body: str) -> dict[str, str]:
    match = MARKER_RE.search(body or "")
    if match is None:
        return {}
    return {"tag": match.group(1), "commit": match.group(2)}


def sha256_bytes(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


class Gh:
    """The only path from this script to the GitHub API."""

    def __init__(self, gh: str = "gh", env: dict | None = None) -> None:
        self.gh = gh
        self.env = env if env is not None else dict(os.environ)

    def call(
        self,
        method: str,
        path: str,
        *,
        fields: dict[str, str | bool] | None = None,
        input_file: Path | None = None,
        accept: str | None = None,
        allow: tuple[int, ...] = (),
    ) -> tuple[int, bytes, dict]:
        """One `gh api` call. Returns (http status, raw bytes, JSON payload).

        `gh api` exits nonzero on 4xx/5xx and prints the status on stderr; the
        status is recovered so a caller can treat 404 as "absent" explicitly
        instead of parsing an error string.
        """
        argv = [self.gh, "api", "-X", method, path]
        if accept:
            argv.extend(["-H", f"Accept: {accept}"])
        for key, value in (fields or {}).items():
            if isinstance(value, bool):
                # GitHub rejects the strings "true"/"false" for boolean
                # properties (HTTP 422). -F sends a typed JSON boolean.
                argv.extend(["-F", f"{key}={'true' if value else 'false'}"])
            else:
                argv.extend(["-f", f"{key}={value}"])
        if input_file is not None:
            argv.extend(["--input", str(input_file)])
        proc = subprocess.run(argv, check=False, capture_output=True, env=self.env)
        if proc.returncode == 0:
            payload = _json_or_empty(proc.stdout)
            return 200, proc.stdout, payload
        text = proc.stderr.decode("utf-8", "replace")
        found = re.search(r"HTTP (\d{3})", text)
        http = int(found.group(1)) if found else 0
        if http in allow:
            return http, proc.stdout, {}
        last = text.strip().splitlines()[-1] if text.strip() else "no output"
        raise PublishRefused(
            "GitHub API call failed",
            f"{method} {path} -> exit {proc.returncode}, HTTP {http or '?'}: {last}",
        )

    def fetch_asset(self, path: str) -> bytes:
        proc = subprocess.run(
            [self.gh, "api", "-H", "Accept: application/octet-stream", path],
            check=False, capture_output=True, env=self.env,
        )
        if proc.returncode != 0:
            text = proc.stderr.decode("utf-8", "replace").strip().splitlines()
            raise PublishRefused(
                "cannot read an asset's bytes back through the authenticated API",
                f"{path}: {text[-1] if text else 'no output'}",
            )
        return proc.stdout

    def token(self) -> str:
        return self.env.get("GH_TOKEN") or self.env.get("GITHUB_TOKEN") or ""


def _json_or_empty(raw: bytes) -> dict:
    if not raw.strip():
        return {}
    try:
        value = json.loads(raw)
    except json.JSONDecodeError:
        return {}
    return value if isinstance(value, dict) else {"value": value}


class Curl:
    """The only path from this script to a public download URL."""

    def __init__(self, curl: str = "curl", env: dict | None = None) -> None:
        self.curl = curl
        self.env = env if env is not None else dict(os.environ)

    def upload(self, url: str, path: Path, token: str) -> dict:
        """POST a file to uploads.github.com as a release asset.

        The upload endpoint is not on api.github.com, and it requires an explicit
        Content-Type. The token goes in a 0600 header file, never in argv.
        """
        import tempfile

        with tempfile.TemporaryDirectory() as tmp:
            header = Path(tmp) / "auth"
            header.write_text(f"Authorization: Bearer {token}\n", encoding="utf-8")
            header.chmod(0o600)
            proc = subprocess.run(
                [
                    self.curl, "-sS", "--max-time", "600", "-X", "POST",
                    "-H", f"@{header}",
                    "-H", "Accept: application/vnd.github+json",
                    "-H", "Content-Type: application/octet-stream",
                    "--data-binary", f"@{path}",
                    "-w", "\n%{http_code}", url,
                ],
                check=False, capture_output=True, env=self.env,
            )
        out = proc.stdout.decode("utf-8", "replace")
        body, _, code = out.rpartition("\n")
        if proc.returncode != 0 or not code.startswith("2"):
            raise PublishRefused(
                "asset upload failed",
                f"POST {url.split('?')[0]} -> curl exit {proc.returncode}, HTTP {code or '?'}",
            )
        return _json_or_empty(body.encode("utf-8"))

    def fetch(self, url: str) -> bytes:
        proc = subprocess.run(
            [self.curl, "-fsSL", "--max-time", "300", url],
            check=False, capture_output=True, env=self.env,
        )
        if proc.returncode != 0:
            raise PublishRefused(
                "public download failed", f"{url}: curl exit {proc.returncode}"
            )
        return proc.stdout


class Publisher:
    def __init__(
        self,
        gh: Gh,
        repo: str,
        tag: str,
        commit: str,
        asset_dir: Path,
        manifest: dict,
        *,
        draft_only: bool = False,
        curl: Curl | None = None,
        run_id: str = "",
        run_attempt: str = "",
        public_base: str | None = None,
    ) -> None:
        self.gh = gh
        self.curl = curl or Curl()
        self.repo = repo
        self.tag = tag
        self.commit = commit
        self.asset_dir = Path(asset_dir)
        self.manifest = manifest
        self.draft_only = draft_only
        self.run_id = run_id
        self.run_attempt = run_attempt
        self.public_base = public_base or (
            f"https://github.com/{repo}/releases/download/{tag}"
        )
        self.uploads = 0
        self.recovered = 0
        self.write_calls: list[str] = []

    # -- reads ------------------------------------------------------------
    def _release_by_tag(self) -> dict | None:
        status, _raw, payload = self.gh.call(
            "GET", f"repos/{self.repo}/releases/tags/{self.tag}", allow=(404,)
        )
        if status != 404:
            return payload
        # The by-tag endpoint serves published releases only: a draft answers
        # 404 even to a contents:write token. The list endpoint includes
        # drafts, so a 404 falls back to matching tag_name there.
        _s, _raw, listing = self.gh.call(
            "GET", f"repos/{self.repo}/releases?per_page=100"
        )
        for release in listing.get("value") or []:
            if str(release.get("tag_name")) == self.tag:
                return release
        return None

    def _assets(self, release: dict) -> dict[str, int]:
        return {
            str(a.get("name")): int(a.get("id"))
            for a in (release.get("assets") or [])
        }

    def _asset_digest(self, asset_id: int) -> str:
        raw = self.gh.fetch_asset(f"repos/{self.repo}/releases/assets/{asset_id}")
        return sha256_bytes(raw)

    def _release_digests(self, release: dict) -> dict[str, str]:
        return {
            name: self._asset_digest(asset_id)
            for name, asset_id in self._assets(release).items()
        }

    # -- gates ------------------------------------------------------------
    def _assert_manifest_binding(self) -> None:
        if self.manifest.get("commit") != self.commit:
            raise PublishRefused(
                "the manifest was not assembled for this commit",
                f"{self.manifest.get('commit')!r} != {self.commit!r}",
            )
        if self.manifest.get("tag") != self.tag:
            raise PublishRefused(
                "the manifest was not assembled for this tag",
                f"{self.manifest.get('tag')!r} != {self.tag!r}",
            )
        published = set(self.manifest.get("published") or [])
        assets = set(self.manifest.get("assets") or {})
        if published != assets:
            raise PublishRefused(
                "the manifest's published set and its digests disagree",
                f"only in published: {sorted(published - assets)}; "
                f"only in assets: {sorted(assets - published)}",
            )

    def _local_bytes_still_match(self) -> None:
        """The directory must still hold the manifest's bytes at upload time."""
        observed = {
            name: contract.sha256_file(self.asset_dir / name)
            for name in self.manifest["assets"]
            if (self.asset_dir / name).is_file()
        }
        try:
            contract.compare(self.manifest, observed, "the assembled directory")
        except contract.AssetError as e:
            raise PublishRefused("the assembled directory changed", str(e)) from e

    def _assert_owned(self, release: dict) -> None:
        found = read_marker(release.get("body") or "")
        if not found:
            raise PublishRefused(
                "unknown draft ownership: the draft carries no release marker",
                f"release {release.get('id')} for {self.tag} was not created by this "
                "workflow; refusing to touch it",
            )
        if found["tag"] != self.tag or not self.commit.startswith(found["commit"]):
            raise PublishRefused(
                "unknown draft ownership: the draft names another release",
                f"marker tag={found['tag']} commit={found['commit']}, this release is "
                f"{self.tag} {self.commit[:12]}",
            )

    def _verify_release_assets(self, release: dict, where: str) -> None:
        """Validate every byte in the release against the manifest."""
        expected = self.manifest["assets"]
        present = self._assets(release)
        extra = sorted(set(present) - set(expected))
        if extra:
            raise PublishRefused(
                f"{where} carries asset(s) this release does not define",
                ", ".join(extra),
            )
        for name in sorted(present):
            digest = self._asset_digest(present[name])
            if digest != expected[name]:
                raise PublishRefused(
                    f"{where}'s {name} has different bytes",
                    f"{digest} != {expected[name]}",
                )

    # -- writes -----------------------------------------------------------
    def _create_draft(self) -> dict:
        self.write_calls.append(WRITE_METHODS[0])
        _status, _raw, payload = self.gh.call(
            "POST",
            f"repos/{self.repo}/releases",
            fields={
                "tag_name": self.tag,
                "name": f"EbbTop {self.tag[1:]}",
                "draft": True,
                "prerelease": False,
                "body": marker(self.tag, self.commit),
            },
        )
        if not payload.get("id"):
            raise PublishRefused("draft creation returned no release id")
        payload.setdefault("draft", True)
        payload.setdefault("assets", [])
        return payload

    def _upload(self, release_id: int, name: str) -> None:
        self.write_calls.append(WRITE_METHODS[1])
        # Assets are uploaded to uploads.github.com, not the REST host, with an
        # explicit Content-Type; the bytes are read from the file, not argv.
        token = self.gh.token()
        if not token:
            raise PublishRefused("no GH_TOKEN available for the asset upload")
        self.curl.upload(
            f"{UPLOAD_BASE}/repos/{self.repo}/releases/{release_id}/assets"
            f"?name={urllib.parse.quote(name, safe='')}",
            self.asset_dir / name,
            token,
        )
        self.uploads += 1

    def _publish(self, release_id: int) -> None:
        self.write_calls.append(WRITE_METHODS[2])
        self.gh.call(
            "PATCH",
            f"repos/{self.repo}/releases/{release_id}",
            fields={"draft": False},
        )

    # -- public verification ---------------------------------------------
    def verify_public(self) -> dict[str, str]:
        verified: dict[str, str] = {}
        for name in self.manifest["published"]:
            url = f"{self.public_base}/{name}"
            digest = sha256_bytes(self.curl.fetch(url))
            if digest != self.manifest["assets"][name]:
                raise PublishRefused(
                    f"public download of {name} has different bytes",
                    f"{url}: {digest} != {self.manifest['assets'][name]}",
                )
            verified[name] = digest
        return verified

    # -- the flow ---------------------------------------------------------
    def run(self) -> dict:
        self._assert_manifest_binding()
        self._local_bytes_still_match()

        release = self._release_by_tag()
        if release is not None and not release.get("draft"):
            return self._handle_published(release)

        if release is None:
            release = self._create_draft()
        else:
            self._assert_owned(release)
            # Every byte already present is validated BEFORE anything is added.
            self._verify_release_assets(release, "the draft")
            self.recovered = len(self._assets(release))

        release_id = int(release["id"])
        present = self._assets(release)
        missing = sorted(
            name for name in self.manifest["published"] if name not in present
        )
        for name in missing:
            self._upload(release_id, name)

        # Read every asset back through the authenticated asset endpoint. This
        # is what makes "public" mean something: nothing is published until all
        # of the bytes have round-tripped.
        reloaded = self._release_by_tag()
        if reloaded is None:
            raise PublishRefused("the draft vanished between upload and verification")
        if not reloaded.get("draft"):
            raise PublishRefused(
                "the release became published during verification",
                "a concurrent publisher moved it; refusing to touch it",
            )
        self._verify_release_assets(reloaded, "the re-read draft")
        try:
            contract.compare(
                self.manifest, self._release_digests(reloaded), "the draft"
            )
        except contract.AssetError as e:
            raise PublishRefused("the draft does not match the manifest", str(e)) from e

        if self.draft_only:
            return {
                "status": "DRAFT_VERIFIED",
                "release_id": release_id,
                "uploads": self.uploads,
                "recovered": self.recovered,
                "public": {},
                "idempotent": False,
            }

        self._publish(release_id)
        public = self.verify_public()
        return {
            "status": "PUBLISHED",
            "release_id": release_id,
            "uploads": self.uploads,
            "recovered": self.recovered,
            "public": public,
            "idempotent": False,
        }

    def _handle_published(self, release: dict) -> dict:
        """A published release: idempotent when the bytes match, refuse otherwise."""
        found = read_marker(release.get("body") or "")
        if found and (
            found["tag"] != self.tag or not self.commit.startswith(found["commit"])
        ):
            raise PublishRefused(
                "the published release names another release",
                f"marker tag={found['tag']} commit={found['commit']}",
            )
        try:
            contract.compare(
                self.manifest, self._release_digests(release),
                f"published release {self.tag}",
            )
        except contract.AssetError as e:
            raise PublishRefused(
                "the published release holds different bytes; leaving it untouched",
                str(e),
            ) from e
        public = self.verify_public()
        return {
            "status": "IDEMPOTENT",
            "release_id": int(release["id"]),
            "uploads": 0,
            "recovered": 0,
            "public": public,
            "idempotent": True,
        }


def build_receipt(
    manifest: dict, result: dict, repo: str, run_id: str, run_attempt: str
) -> dict:
    return {
        "schema": RECEIPT_SCHEMA,
        "repository": repo,
        "tag": manifest["tag"],
        "version": manifest["version"],
        "commit": manifest["commit"],
        "release_id": result["release_id"],
        "status": result["status"],
        "idempotent": result["idempotent"],
        "uploads": result["uploads"],
        "recovered_assets": result["recovered"],
        "assets": manifest["assets"],
        "published": manifest["published"],
        "workflow_run_id": run_id,
        "workflow_run_attempt": run_attempt,
        "public_verified": sorted(result["public"]),
    }


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(
        description="Draft-first GitHub release publication"
    )
    parser.add_argument("--repo", required=True)
    parser.add_argument("--tag", required=True)
    parser.add_argument("--commit", required=True)
    parser.add_argument("--asset-dir", required=True, type=Path)
    parser.add_argument("--manifest", required=True, type=Path)
    parser.add_argument("--draft-only", action="store_true")
    parser.add_argument("--receipt-out", default=None, type=Path)
    parser.add_argument("--gh", default=os.environ.get("GH", "gh"))
    parser.add_argument("--curl", default=os.environ.get("CURL", "curl"))
    parser.add_argument("--run-id", default=os.environ.get("GITHUB_RUN_ID", ""))
    parser.add_argument(
        "--run-attempt", default=os.environ.get("GITHUB_RUN_ATTEMPT", "")
    )
    args = parser.parse_args(argv)

    try:
        manifest = json.loads(args.manifest.read_text(encoding="utf-8"))
    except (OSError, json.JSONDecodeError) as e:
        print(f"publish: REFUSED cannot read the manifest: {e}", file=sys.stderr)
        return REFUSED

    publisher = Publisher(
        Gh(args.gh), args.repo, args.tag, args.commit, args.asset_dir, manifest,
        draft_only=args.draft_only, curl=Curl(args.curl),
        run_id=args.run_id, run_attempt=args.run_attempt,
    )
    try:
        result = publisher.run()
    except (PublishRefused, contract.AssetError) as e:
        if isinstance(e, PublishRefused):
            detail = f": {e.detail}" if e.detail else ""
            print(f"publish: REFUSED {e.reason}{detail}", file=sys.stderr)
        else:
            print(f"publish: REFUSED {e}", file=sys.stderr)
        return REFUSED

    receipt = build_receipt(manifest, result, args.repo, args.run_id, args.run_attempt)
    text = json.dumps(receipt, indent=2, sort_keys=True) + "\n"
    if args.receipt_out is not None:
        Path(args.receipt_out).parent.mkdir(parents=True, exist_ok=True)
        Path(args.receipt_out).write_text(text, encoding="utf-8")
    print(
        f"publish: {result['status']} release {result['release_id']} "
        f"uploads={result['uploads']} recovered={result['recovered']} "
        f"public_verified={len(result['public'])}"
    )
    sys.stdout.write(text)
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
