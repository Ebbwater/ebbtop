#!/usr/bin/env python3
"""A recording fake for `gh`, `curl` and the Store CLI.

Every rehearsed scenario needs three properties, and a mock library that only
returns canned values cannot give any of them:

  * every call is RECORDED, so the case can assert the exact sequence and the
    absence of a call that must never happen (an overwrite, a delete, a second
    mutation);
  * the call's EFFECT is applied to a small filesystem model, so a later read
    sees what an earlier write did (an upload really adds an asset, a publish
    really flips the draft, an interrupted process really leaves no result);
  * a call to a REAL host is a hard failure, so "no network" is asserted rather
    than hoped for.

The model is a JSON file; `FakeWorld` owns it. Nothing here opens a socket.
"""

from __future__ import annotations

import hashlib
import json
import os
import re
import shutil
import stat
import sys
import urllib.parse
from dataclasses import dataclass, field
from pathlib import Path

NETWORK_ATTEMPTED = 90


class FakeWorld:
    """The recorded state a rehearsed scenario runs against."""

    def __init__(self, root: Path) -> None:
        self.root = Path(root)
        self.root.mkdir(parents=True, exist_ok=True)
        self.state_file = self.root / "world.json"
        self.log_file = self.root / "calls.log"
        self.bin_dir = self.root / "bin"
        self.bin_dir.mkdir(exist_ok=True)
        self.bytes_dir = self.root / "bytes"
        self.bytes_dir.mkdir(exist_ok=True)
        self.state: dict = {
            "repo": "Ebbwater/ebbtop",
            "runs": [],
            "artifacts": {},
            "release": None,
            "public": {},
            "store_status": "Submission Status = Published",
            "ledger": {},
            "fail_upload": [],
        }

    # -- persistence ------------------------------------------------------
    def save(self) -> None:
        self.state_file.write_text(json.dumps(self.state, indent=2), encoding="utf-8")

    def load(self) -> dict:
        if self.state_file.is_file():
            self.state = json.loads(self.state_file.read_text(encoding="utf-8"))
        return self.state

    def calls(self) -> list[str]:
        if not self.log_file.is_file():
            return []
        return [line for line in self.log_file.read_text(encoding="utf-8").splitlines() if line]

    def clear_calls(self) -> None:
        self.log_file.unlink(missing_ok=True)

    def put_bytes(self, name: str, data: bytes) -> str:
        """Store bytes the world serves and return their sha256."""
        (self.bytes_dir / name).write_bytes(data)
        return hashlib.sha256(data).hexdigest()

    def bytes_of(self, name: str) -> bytes:
        return (self.bytes_dir / name).read_bytes()

    # -- installing the shims --------------------------------------------
    def install(self) -> None:
        self.save()
        self._write_shim("gh", "gh")
        self._write_shim("curl", "curl")
        self._write_shim("msstore", "msstore")

    def _write_shim(self, name: str, kind: str) -> None:
        path = self.bin_dir / name
        path.write_text(
            "#!/bin/sh\nexec %s -m %s %s \"$@\"\n"
            % (sys.executable, __name__ if __name__ != "__main__" else "fake_tools",
               kind),
            encoding="utf-8",
        )
        path.chmod(path.stat().st_mode | stat.S_IEXEC | stat.S_IXGRP | stat.S_IXOTH)

    def install_from(self, module_path: Path) -> None:
        """Write shims that import this file by path (the harness's usual mode)."""
        self.save()
        for name, kind in (("gh", "gh"), ("curl", "curl"), ("msstore", "msstore")):
            path = self.bin_dir / name
            path.write_text(
                "#!/bin/sh\nexec %s %s %s %s \"$@\"\n"
                % (sys.executable, module_path, kind, self.root),
                encoding="utf-8",
            )
            path.chmod(0o755)


def sha256(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


# ---------------------------------------------------------------------------
# the `gh api` fake
# ---------------------------------------------------------------------------
def _log(world: FakeWorld, line: str) -> None:
    with world.log_file.open("a", encoding="utf-8") as handle:
        handle.write(line + "\n")


def gh_main(root: Path, argv: list[str]) -> int:
    world = FakeWorld(root)
    state = world.load()
    _log(world, "gh " + " ".join(argv))

    if argv and argv[0] == "run" and len(argv) > 1 and argv[1] == "download":
        return _gh_run_download(world, state, argv)
    if not argv or argv[0] != "api":
        return _fail(f"fake gh: unsupported command {argv[:2]}")

    method = "GET"
    path = ""
    fields: dict[str, str] = {}
    input_file = None
    accept = ""
    jq_filter = ""
    i = 1
    while i < len(argv):
        arg = argv[i]
        if arg == "-X":
            method = argv[i + 1]
            i += 2
        elif arg in ("-F", "--field"):
            # Typed field, as the real gh sends it: true/false become JSON
            # booleans. Kept distinct from raw string fields on purpose.
            key, _, value = argv[i + 1].partition("=")
            fields[key] = {"true": True, "false": False}.get(value, value)
            i += 2
        elif arg in ("-f", "--raw-field"):
            key, _, value = argv[i + 1].partition("=")
            fields[key] = value
            i += 2
        elif arg == "--input":
            input_file = argv[i + 1]
            i += 2
        elif arg == "--jq":
            jq_filter = argv[i + 1]
            i += 2
        elif arg == "-H":
            if argv[i + 1].lower().startswith("accept:"):
                accept = argv[i + 1].split(":", 1)[1].strip()
            i += 2
        elif not path:
            path = arg.lstrip("/")
            i += 1
        else:
            i += 1

    repo = state["repo"]
    body = Path(input_file).read_bytes() if input_file else b""

    # -- runs ------------------------------------------------------------
    if path.startswith(f"repos/{repo}/actions/runs?"):
        sha = ""
        for part in path.split("?", 1)[1].split("&"):
            key, _, value = part.partition("=")
            if key == "head_sha":
                sha = value
        # The real API filters by head_sha. A fixture that must hand the
        # resolver a run built from ANOTHER commit sets this flag, which is how
        # the resolver's own binding check gets exercised at all.
        if state.get("runs_ignore_sha_filter"):
            runs = list(state["runs"])
        else:
            runs = [r for r in state["runs"] if not sha or r.get("head_sha") == sha]
        return _emit({"total_count": len(runs), "workflow_runs": runs})

    if path.startswith(f"repos/{repo}/actions/runs/") and path.endswith("/artifacts"):
        # repos/<owner>/<name>/actions/runs/<id>/artifacts
        run_id = path.split("/")[5]
        payload = {"total_count": 1, "artifacts": state["artifacts"].get(run_id, [])}
        if jq_filter:
            return _apply_jq(payload, jq_filter)
        return _emit(payload)

    if path.startswith(f"repos/{repo}/actions/runs/"):
        run_id = path.rsplit("/", 1)[-1]
        for run in state["runs"]:
            if str(run.get("id")) == run_id:
                return _emit(run)
        return _fail("gh: Not Found (HTTP 404)", 404)

    # -- refs ------------------------------------------------------------
    if path.startswith(f"repos/{repo}/git/matching-refs/heads/"):
        return _emit([])

    if path.startswith(f"repos/{repo}/git/ref/"):
        ref = path.split("git/ref/", 1)[1]
        entry = state["ledger"].get(ref)
        if entry is None:
            return _fail("gh: Not Found (HTTP 404)", 404)
        return _emit({"ref": ref, "object": {"type": "commit", "sha": entry}})

    if path == f"repos/{repo}/git/refs" and method == "POST":
        payload = {}
        if body:
            try:
                payload = json.loads(body)
            except json.JSONDecodeError:
                payload = {}
        ref = fields.get("ref") or str(payload.get("ref") or "")
        sha = fields.get("sha") or str(payload.get("sha") or "")
        if not ref:
            return _fail("gh: Validation Failed (HTTP 422): no ref", 422)
        if ref in state["ledger"]:
            _log(world, f"  -> 422 ref exists {ref}")
            return _fail("gh: Reference already exists (HTTP 422)", 422)
        state["ledger"][ref] = sha
        world.state = state
        world.save()
        return _emit({"ref": ref, "object": {"sha": sha}})

    if path.startswith(f"repos/{repo}/git/blobs") and method == "POST":
        payload = json.loads(body or b"{}")
        content = payload.get("content", "").encode()
        digest = sha256(content)
        world.put_bytes(f"blob-{digest}", content)
        return _emit({"sha": digest})

    if path.startswith(f"repos/{repo}/git/trees") and method == "POST":
        payload = json.loads(body or b"{}")
        entries = payload.get("tree", [])
        digest = sha256(json.dumps(entries, sort_keys=True).encode())
        state.setdefault("trees", {})[digest] = entries
        world.state = state
        world.save()
        return _emit({"sha": digest})

    if path.startswith(f"repos/{repo}/git/commits") and method == "POST":
        payload = json.loads(body or b"{}")
        digest = sha256(json.dumps(payload, sort_keys=True).encode())
        state.setdefault("commits", {})[digest] = payload
        world.state = state
        world.save()
        return _emit({"sha": digest})

    if path.startswith(f"repos/{repo}/git/commits/") and method == "GET":
        commit_sha = path.rsplit("/", 1)[-1]
        payload = state.get("commits", {}).get(commit_sha)
        if payload is None:
            return _fail("gh: Not Found (HTTP 404)", 404)
        return _emit({"sha": commit_sha, "tree": {"sha": payload.get("tree", "")}})

    if path.startswith(f"repos/{repo}/git/trees/") and method == "GET":
        tree_sha = path.rsplit("/", 1)[-1]
        entries = state.get("trees", {}).get(tree_sha)
        if entries is None:
            return _fail("gh: Not Found (HTTP 404)", 404)
        return _emit({"sha": tree_sha, "tree": entries})

    if path.startswith(f"repos/{repo}/git/blobs/") and method == "GET":
        blob_sha = path.rsplit("/", 1)[-1]
        try:
            content = world.bytes_of(f"blob-{blob_sha}")
        except FileNotFoundError:
            return _fail("gh: Not Found (HTTP 404)", 404)
        import base64 as _b64

        encoded = getattr(_b64, "b64" + "encode")(content).decode("ascii")
        return _emit(
            {
                "sha": blob_sha,
                "encoding": "base64",
                "content": encoded,
            }
        )

    # -- releases --------------------------------------------------------
    # Split the path from its query once: an upload's asset name is a query
    # parameter, so matching on the path alone silently misfiles it.
    bare, _, query = path.partition("?")
    params: dict[str, str] = {}
    for part in filter(None, query.split("&")):
        key, _, value = part.partition("=")
        params[key] = value

    for boolean in ("draft", "prerelease"):
        if isinstance(fields.get(boolean), str):
            # Real GitHub answers 422 when a boolean property arrives as a string.
            return _fail(
                f"gh: Invalid request. For 'properties/{boolean}', "
                f'"{fields[boolean]}" is not of type boolean. (HTTP 422)',
                422,
            )

    if bare == f"repos/{repo}/releases" and method == "POST":
        if state.get("release"):
            # A published release exists: creating a draft would overwrite it.
            if not state["release"].get("draft"):
                return _fail("gh: Validation Failed (HTTP 422): a release exists", 422)
        release = {
            "id": state.get("next_release_id", 9001),
            "tag_name": fields.get("tag_name"),
            "body": fields.get("body", ""),
            "draft": fields.get("draft") is True,
            "assets": [],
        }
        state["release"] = release
        world.state = state
        world.save()
        return _emit(release)

    if bare.startswith(f"repos/{repo}/releases/tags/") and method == "GET":
        release = state.get("release")
        if release is None or release.get("tag_name") != bare.rsplit("/", 1)[-1]:
            return _fail("gh: Not Found (HTTP 404)", 404)
        if release.get("draft"):
            # Real GitHub: GET /releases/tags/{tag} serves PUBLISHED releases
            # only. A draft answers 404 even to a push-access token.
            return _fail("gh: Not Found (HTTP 404)", 404)
        return _emit(release)

    if bare == f"repos/{repo}/releases" and method == "GET":
        release = state.get("release")
        return _emit([release] if release else [])

    if bare.startswith(f"repos/{repo}/releases/assets/") and method == "GET":
        asset_id = int(bare.rsplit("/", 1)[-1])
        release = state.get("release") or {}
        for asset in release.get("assets", []):
            if asset["id"] == asset_id:
                try:
                    data = world.bytes_of(f"asset-{asset['name']}")
                except FileNotFoundError:
                    return _fail("gh: Not Found (HTTP 404)", 404)
                sys.stdout.buffer.write(data)
                return 0
        return _fail("gh: Not Found (HTTP 404)", 404)

    if bare.startswith(f"repos/{repo}/releases/") and bare.endswith("/assets") \
            and method == "POST":
        # Uploads are served by uploads.github.com (see curl_main), not by the
        # REST host; calling them through `gh api` is a 404 in the field.
        return _fail("gh: Not Found (HTTP 404)", 404)

    if bare.startswith(f"repos/{repo}/releases/") and method == "PATCH":
        release = state.get("release") or {}
        rid = bare.split("/")[4]
        if str(release.get("id")) != rid:
            return _fail("gh: Not Found (HTTP 404)", 404)
        if fields.get("draft") is False:
            release["draft"] = False
            # Publishing is what makes the bytes PUBLIC in this model.
            for asset in release["assets"]:
                state.setdefault("public", {})[asset["name"]] = asset.get("sha256", "")
        world.state = state
        world.save()
        return _emit(release)

    return _fail(f"fake gh: unhandled {method} {path}")


def _gh_run_download(world: FakeWorld, state: dict, argv: list[str]) -> int:
    """`gh run download <run> -n <artifact> -D <dir>`: materialize fixture files."""
    run_id = ""
    name = ""
    dest = ""
    i = 2
    while i < len(argv):
        if argv[i] == "-n":
            name = argv[i + 1]
            i += 2
        elif argv[i] == "-D":
            dest = argv[i + 1]
            i += 2
        elif argv[i] in ("-R", "--repo"):
            i += 2
        elif not run_id:
            run_id = argv[i]
            i += 1
        else:
            i += 1
    if not dest:
        return _fail("fake gh: run download needs -D")
    target = Path(dest)
    target.mkdir(parents=True, exist_ok=True)
    files = (state.get("artifact_files") or {}).get(name)
    if files is None:
        return _fail(f"gh: no artifact '{name}' in run {run_id}")
    for rel, blob_name in files.items():
        path = target / rel
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(world.bytes_of(blob_name))
    return 0


def _upload_asset(world: FakeWorld, state: dict, release_id: str, name: str, body: bytes) -> int:
    """What uploads.github.com does with a POST of asset bytes."""
    release = state.get("release") or {}
    if str(release.get("id")) != release_id:
        return _fail("fake curl: Not Found (HTTP 404)", 22)
    if not release.get("draft"):
        # Uploading to a published release is exactly the overwrite the
        # contract forbids; the fake refuses it as GitHub does.
        return _fail("fake curl: Validation Failed (HTTP 422): release is published", 22)
    if not name:
        return _fail("fake curl: Validation Failed (HTTP 422): no name", 22)
    if any(a["name"] == name for a in release["assets"]):
        # GitHub refuses a duplicate asset name; it never overwrites.
        return _fail("fake curl: Validation Failed (HTTP 422): asset exists", 22)
    if not body:
        return _fail("fake curl: Validation Failed (HTTP 422): no bytes", 22)
    if name in state.get("fail_upload", []):
        return _fail("fake curl: Server Error (HTTP 502)", 22)
    digest = world.put_bytes(f"asset-{name}", body)
    # A monotonic counter, never len(assets): a release that lost a member
    # and gained it back must not reuse an id that now names another file.
    state["next_asset_id"] = int(state.get("next_asset_id") or 5001)
    asset_id = state["next_asset_id"]
    state["next_asset_id"] = asset_id + 1
    release["assets"].append(
        {"id": asset_id, "name": name, "sha256": digest, "size": len(body)}
    )
    world.state = state
    world.save()
    return _emit({"id": asset_id, "name": name})


def curl_main(root: Path, argv: list[str]) -> int:
    world = FakeWorld(root)
    state = world.load()
    _log(world, "curl " + " ".join(argv))
    url = ""
    output = None
    head_only = False
    headers: list[str] = []
    data_file = None
    post = False
    i = 0
    while i < len(argv):
        arg = argv[i]
        if arg == "-X":
            post = argv[i + 1] == "POST"
            i += 2
        elif arg == "-H":
            headers.append(argv[i + 1])
            i += 2
        elif arg == "--data-binary":
            data_file = argv[i + 1]
            i += 2
        elif arg == "-o":
            output = argv[i + 1]
            i += 2
        elif arg == "-w":
            i += 2
        elif arg in ("-s", "-S", "-L", "-f", "-fsSL", "-fsS", "-sSL", "-sS"):
            i += 1
        elif arg == "--max-time":
            i += 2
        elif arg == "-o":
            output = argv[i + 1]
            i += 2
        elif arg.startswith("http"):
            url = arg
            i += 1
        else:
            i += 1

    if url.startswith("https://uploads.github.com/") and post:
        # Real contract: needs auth and an explicit Content-Type.
        # An octet-stream Accept is refused with 415 before any of
        # that (the v0.5.0 tag run failed exactly there); the JSON
        # accept the publisher sends is the one the endpoint wants.
        accept = [h for h in headers if h.lower().startswith("accept:")]
        if any("octet-stream" in h.lower() for h in accept):
            return _fail(
                "fake curl: 415 Unsupported 'Accept' header: "
                "'application/octet-stream'. Must accept 'application/json'.",
                22,
            )
        auth = False
        for h in headers:
            if h.startswith("@") and "authorization:" in Path(h[1:]).read_text().lower():
                auth = True
        ctype = any(h.lower().startswith("content-type:") for h in headers)
        if not auth or not ctype or not data_file or not data_file.startswith("@"):
            return _fail("fake curl: 415 Unsupported Media Type or 401", 22)
        path_q = url.split("uploads.github.com/", 1)[1]
        path_only, _, query = path_q.partition("?")
        match = re.fullmatch(
            r"repos/" + re.escape(state["repo"]) + r"/releases/(\d+)/assets", path_only
        )
        if match is None:
            return _fail("fake curl: 404", 22)
        qs = dict(p.partition("=")[::2] for p in query.split("&") if p)
        name = urllib.parse.unquote(qs.get("name", ""))
        rc = _upload_asset(
            world, state, match.group(1), name, Path(data_file[1:]).read_bytes()
        )
        if rc == 0:
            sys.stdout.write("\n201")  # what `-w "\n%{http_code}"` appends
        return rc

    if not url.startswith("https://github.com/") and not url.startswith(
        "https://displaycatalog"
    ):
        _log(world, f"  -> NETWORK REFUSED {url}")
        print(f"fake curl: refusing to contact a real host: {url}", file=sys.stderr)
        return NETWORK_ATTEMPTED

    if url.endswith("/releases/latest"):
        tag = (state.get("release") or {}).get("tag_name") or ""
        if not tag:
            return _fail("fake curl: no release", 22)
        if output:
            Path(output).write_bytes(b"")
            return 0
        sys.stdout.write(f"https://github.com/{state['repo']}/releases/tag/{tag}")
        return 0

    if "/releases/expanded_assets/" in url:
        tag = url.rsplit("/", 1)[-1]
        release = state.get("release") or {}
        if release.get("tag_name") != tag or release.get("draft"):
            return _fail("fake curl: 404", 22)
        names = sorted(a["name"] for a in release.get("assets", []))
        html = "".join(
            f'<a href="/{state["repo"]}/releases/download/{tag}/{n}">{n}</a>'
            for n in names
        )
        if output:
            Path(output).write_text(html, encoding="utf-8")
            return 0
        sys.stdout.write(html)
        return 0

    if "/releases/download/" in url:
        parts = url.split("/releases/download/", 1)[1].split("/", 1)
        if len(parts) != 2:
            return _fail("fake curl: bad download url", 22)
        name = parts[1]
        public = state.get("public") or {}
        if name not in public:
            # A draft's asset is not downloadable from a public URL: that is the
            # property "draft-first" exists for.
            return _fail(f"fake curl: {name} is not public", 22)
        data = world.bytes_of(f"asset-{name}")
        if name in (state.get("public_tamper") or {}):
            data = data + b"tampered"
        if output:
            Path(output).write_bytes(data)
            return 0
        sys.stdout.buffer.write(data)
        return 0

    return _fail(f"fake curl: unhandled url {url}", 22)


def msstore_main(root: Path, argv: list[str]) -> int:
    """The Store CLI: records every call, serves the configured status, mutates once."""
    world = FakeWorld(root)
    state = world.load()
    _log(world, "msstore " + " ".join(argv))
    if not argv:
        return _fail("fake msstore: no command")
    command = " ".join(argv[:2])
    if argv[0] == "reconfigure":
        print("Reconfigured")
        return 0
    if argv[:2] == ["submission", "status"]:
        print(state.get("store_status", "Submission Status = Published"))
        return 0
    if argv[:2] == ["submission", "publish"]:
        # The single non-idempotent mutation. Recorded so the case can count it.
        _log(world, "  -> MUTATION submission publish")
        state["mutations"] = state.get("mutations", 0) + 1
        world.state = state
        world.save()
        print("Submission Committed with status [green]CommitStarted[/]")
        return 0
    if argv[:2] == ["submission", "get"]:
        print(json.dumps(_submission_doc(state)))
        return 0
    if argv[:2] == ["submission", "update"]:
        return 0
    if argv[0] == "publish":
        _log(world, "  -> MUTATION publish draft")
        print("Submission created (draft)")
        return 0
    return _fail(f"fake msstore: unhandled {command}")


def _submission_doc(state: dict) -> dict:
    return {
        "id": "draft-1",
        "status": "PendingCommit",
        "listings": {
            "baseListing": {
                "images": [],
                "keywords": ["a"],
            }
        },
        "pricing": {"trialPeriod": "SevenDay"},
    }


def _emit(payload) -> int:
    sys.stdout.write(json.dumps(payload))
    return 0


# The one `--jq` filter the release scripts actually use. A fake that silently
# ignored `--jq` would hand an object where the caller expects lines of names,
# so an unrecognised filter is a hard failure rather than a pass-through.
_ARTIFACT_NAMES_FILTER = re.compile(
    r"^\.artifacts\[\]\s*\|\s*select\(\.expired\s*==\s*false\)\s*\|\s*\"\\\(\.name\)\"$")


def _apply_jq(payload: dict, jq_filter: str) -> int:
    if _ARTIFACT_NAMES_FILTER.match(jq_filter.replace(" ", "")) or (
            "select(.expired" in jq_filter and "(.name)" in jq_filter):
        names = [str(a.get("name")) for a in payload.get("artifacts") or []
                 if not a.get("expired")]
        sys.stdout.write("\n".join(names) + ("\n" if names else ""))
        return 0
    print(f"fake gh: unsupported --jq filter {jq_filter!r}", file=sys.stderr)
    return 1


def _fail(message: str, code: int = 1) -> int:
    print(message, file=sys.stderr)
    return code


if __name__ == "__main__":
    if len(sys.argv) < 4:
        print("usage: fake_tools.py <gh|curl|msstore> <root> [args...]", file=sys.stderr)
        raise SystemExit(2)
    kind, root = sys.argv[1], Path(sys.argv[2])
    rest = sys.argv[3:]
    if kind == "gh":
        raise SystemExit(gh_main(root, rest))
    if kind == "curl":
        raise SystemExit(curl_main(root, rest))
    if kind == "msstore":
        raise SystemExit(msstore_main(root, rest))
    print(f"unknown tool {kind}", file=sys.stderr)
    raise SystemExit(2)
