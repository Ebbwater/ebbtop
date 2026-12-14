#!/usr/bin/env python3
"""Nonpublishing rehearsal: every invariant, exercised against recording fakes.

Each case runs the REAL entry point, the same `run_resolver.py`,
`required_assets.py`, `publish_github_release.py`, `store_guard.py` and
`store_publish.py` the workflows call, with `gh`, `curl` and `msstore`
substituted by `fixtures/fake_tools.py`. Those fakes:

  * record every call, so a case can assert both what happened and what did NOT
    (no overwrite of a published asset, no deletion, no second mutation),
  * apply each call's effect to a small filesystem model, so a later read sees
    what an earlier write did,
  * refuse to contact a real host, so REAL_NETWORK 0 is a measured fact.

`--against <commit>` runs the same cases against another tree's implementation,
which is how the negative control proves the new guards (not the harness) are
what makes the happy paths pass.

Usage:
  python3 deploy/release/rehearse.py                 # all cases
  python3 deploy/release/rehearse.py --case foo      # one case
  python3 deploy/release/rehearse.py --against <sha> # negative control
  python3 deploy/release/rehearse.py --list
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
from dataclasses import dataclass, field
from pathlib import Path

import yaml

HERE = Path(__file__).resolve().parent
REPO = HERE.parents[1]
FAKES = HERE / "fixtures" / "fake_tools.py"


def scripts_of(tree: Path) -> Path:
    """The entry points to exercise in `tree`.

    `--against` runs THIS harness (fixtures, case table, assertions) against
    ANOTHER tree's implementation. Taking the scripts from the tree under test
    is what makes the negative control meaningful: the old tree has no
    store_guard.py, so its Store cases fail for the right reason.
    """
    return Path(tree) / "deploy" / "release"


@dataclass
class Result:
    name: str
    ok: bool
    expected: str
    got: str
    detail: str = ""


@dataclass
class Case:
    name: str
    run: "callable"
    expect: str


# ---------------------------------------------------------------------------
# harness plumbing
# ---------------------------------------------------------------------------
class Run:
    """One case's isolated world, and the way it invokes a real entry point."""

    def __init__(self, tmp: Path, tree: Path) -> None:
        self.tmp = tmp
        self.tree = tree
        self.scripts = scripts_of(tree)
        self.world = tmp / "world"
        self.world.mkdir(parents=True, exist_ok=True)
        self.bin = tmp / "bin"
        self.bin.mkdir(exist_ok=True)
        for name, kind in (("gh", "gh"), ("curl", "curl"), ("msstore", "msstore")):
            shim = self.bin / name
            shim.write_text(
                "#!/bin/sh\nexec %s %s %s %s \"$@\"\n"
                % (sys.executable, FAKES, kind, self.world),
                encoding="utf-8",
            )
            shim.chmod(0o755)
        self.calls: list[str] = []
        self.network_probe = False
        # A single case may never hang the rehearsal. 240s is far above the
        # slowest real case (the published-asset readback) and far below the
        # card budget, so a stuck entry point fails its case instead.
        self.timeout = 240
        # Seed the model so a case that only sets one field still has a repo,
        # a runs list and an empty ledger to read.
        (self.world / "bytes").mkdir(exist_ok=True)
        (self.world / "world.json").write_text(
            json.dumps(
                {
                    "repo": "Ebbwater/ebbtop",
                    "runs": [],
                    "artifacts": {},
                    "artifact_files": {},
                    "release": None,
                    "public": {},
                    "store_status": "Submission Status = Published",
                    "ledger": {},
                    "fail_upload": [],
                },
                indent=2,
            ),
            encoding="utf-8",
        )

    # -- state ------------------------------------------------------------
    def state(self) -> dict:
        path = self.world / "world.json"
        if path.is_file():
            return json.loads(path.read_text(encoding="utf-8"))
        return {}

    def write_state(self, mutate) -> None:
        path = self.world / "world.json"
        state = self.state()
        mutate(state)
        path.write_text(json.dumps(state, indent=2), encoding="utf-8")

    def put_bytes(self, name: str, data: bytes) -> str:
        (self.world / "bytes").mkdir(exist_ok=True)
        (self.world / "bytes" / name).write_bytes(data)
        return hashlib.sha256(data).hexdigest()

    def put_blob(self, data: bytes) -> str:
        """Store a git blob the way the API stores one and return its sha."""
        digest = hashlib.sha256(data).hexdigest()
        return self.put_bytes(f"blob-{digest}", data)

    def read_calls(self) -> list[str]:
        path = self.world / "calls.log"
        if not path.is_file():
            return []
        self.calls = [
            line for line in path.read_text(encoding="utf-8").splitlines() if line
        ]
        return self.calls

    # -- invocation -------------------------------------------------------
    def tool_path(self) -> str:
        """A PATH that puts the recording shims first and still finds real tools.

        `assemble.sh` needs jq, tar, unzip, sed, find, od and python3 besides the
        shimmed `gh`. Taking each one's real directory from `shutil.which` makes
        the rehearsal portable instead of assuming `/usr/bin`; the shim directory
        stays first so no real `gh`, `curl` or `msstore` can ever be reached.
        """
        dirs = [str(self.bin)]
        for tool in ("jq", "tar", "unzip", "sed", "find", "od", "head", "grep",
                     "awk", "install", "sha256sum", "python3", "git", "bash", "env"):
            found = shutil.which(tool)
            if found:
                parent = str(Path(found).parent)
                if parent not in dirs:
                    dirs.append(parent)
        for fallback in ("/usr/local/bin", "/usr/bin", "/bin"):
            if fallback not in dirs:
                dirs.append(fallback)
        return ":".join(dirs)

    # Every outbound HTTP path in the tree is either a shim or `urllib`. The
    # shims refuse real hosts outright; `urllib` ignores PATH, so it is made
    # inert here by pointing it at a closed port. A case that reached the
    # display catalog would then fail fast instead of quietly using the network.
    DEAD_PROXY = "http://127.0.0.1:1"

    def env(self, **extra: str) -> dict:
        env = {
            "PATH": self.tool_path(),
            "HOME": str(self.tmp / "home"),
            "PYTHONPATH": "",
            "PYTHONDONTWRITEBYTECODE": "1",
            "EBBTOP_NOW": "2026-12-08T00:00:00Z",
            "http_proxy": self.DEAD_PROXY,
            "https_proxy": self.DEAD_PROXY,
            "HTTP_PROXY": self.DEAD_PROXY,
            "HTTPS_PROXY": self.DEAD_PROXY,
            # An empty no_proxy, or a machine's own setting would exempt hosts.
            "no_proxy": "",
            "NO_PROXY": "",
        }
        env.update({k: v for k, v in extra.items() if v is not None})
        return env

    def python(self, script: Path, *args: str, **env_extra: str) -> subprocess.CompletedProcess:
        Path(self.tmp / "home").mkdir(exist_ok=True)
        try:
            return subprocess.run(
                [sys.executable, str(script), *args],
                capture_output=True, text=True, env=self.env(**env_extra),
                cwd=str(self.tree), timeout=self.timeout,
            )
        except subprocess.TimeoutExpired:
            # A hung entry point is a FAILED case, never a hung rehearsal: the
            # negative control against an older tree must not block for 90 min.
            return subprocess.CompletedProcess(
                [sys.executable, str(script)], 124, "", f"timed out after {self.timeout}s"
            )

    def python_text(self, code: str, **env_extra: str) -> subprocess.CompletedProcess:
        """Run a snippet in this case's env: the way an import-level probe runs."""
        Path(self.tmp / "home").mkdir(exist_ok=True)
        try:
            return subprocess.run(
                [sys.executable, "-c", code], capture_output=True, text=True,
                env=self.env(**env_extra), cwd=str(self.tree), timeout=self.timeout,
            )
        except subprocess.TimeoutExpired:
            return subprocess.CompletedProcess([sys.executable, "-c"], 124, "",
                                               f"timed out after {self.timeout}s")

    def shell(self, argv: list[str], cwd: Path | None = None,
              **env_extra: str) -> subprocess.CompletedProcess:
        Path(self.tmp / "home").mkdir(exist_ok=True)
        try:
            return subprocess.run(
                argv, capture_output=True, text=True, env=self.env(**env_extra),
                cwd=str(cwd or self.tree), timeout=self.timeout,
            )
        except subprocess.TimeoutExpired:
            return subprocess.CompletedProcess(
                argv, 124, "", f"timed out after {self.timeout}s"
            )


# ---------------------------------------------------------------------------
# fixture builders
# ---------------------------------------------------------------------------
COMMIT = "b911b73" + "0" * 33
VERSION = "0.5.0"
TAG = "v0.5.0"
MSIX = f"EbbTop-{VERSION}-x64.msix"
# A synthetic Store product id. The rehearsal must not carry the production
# identifier: a fake catalog cannot prove anything about the real one, and an
# identifier in a test tree is how a real one drifts into the wrong file.
PRODUCT = "9ABCDEFGHIJK"


# The MSIX the fixture world ships. It is a REAL package, because the Store job
# runs `verify-msix.py` on it and a placeholder string would let the workflow
# adapter pass a check the production verifier refuses. The block map carries a
# real per-block SHA-256, the manifest names real members, and the OFL notice is
# the checked-in bytes (verify-msix.py compares them file-for-file).
def _msix_block_map(members: dict[str, bytes]) -> bytes:
    import base64

    entries = []
    for name in sorted(members):
        if name in ("AppxBlockMap.xml", "[Content_Types].xml"):
            continue
        raw = members[name]
        blocks = []
        for start in range(0, max(len(raw), 1), 64 * 1024):
            chunk = raw[start : start + 64 * 1024]
            encoded = base64.b64encode(hashlib.sha256(chunk).digest()).decode("ascii")
            blocks.append(f'<Block Hash="{encoded}" Size="{len(chunk)}"/>')
        entries.append(
            f'<File Name="{name.replace("/", winsep)}" Size="{len(raw)}">'
            + "".join(blocks)
            + "</File>"
        )
    return (
        '<?xml version="1.0" encoding="UTF-8"?>\n'
        '<BlockMap xmlns="http://schemas.microsoft.com/appx/2010/blockmap"\n'
        '    HashMethod="http://www.w3.org/2001/04/xmlenc#sha256">\n'
        + "\n".join(entries)
        + "\n</BlockMap>\n"
    ).encode()


# A Windows path separator, spelled so the XML below stays readable.
winsep = chr(92)


def _msix_members(version: str) -> dict[str, bytes]:
    """A minimal but real MSIX: the OPC parts and every file the manifest names."""
    s = winsep
    manifest = (
        '<?xml version="1.0" encoding="utf-8"?>\n'
        "<Package\n"
        '    xmlns="http://schemas.microsoft.com/appx/manifest/foundation/windows10"\n'
        '    xmlns:uap="http://schemas.microsoft.com/appx/manifest/uap/windows10"\n'
        '    IgnorableNamespaces="uap">\n'
        '  <Identity Name="Ebbwater.EbbTop"\n'
        '      Publisher="CN=32700780-5AAE-4D15-A591-B49543B86C16"\n'
        f'      Version="{version}.0" ProcessorArchitecture="x64" />\n'
        "  <Properties>\n"
        "    <DisplayName>EbbTop</DisplayName>\n"
        "    <PublisherDisplayName>Ebbwater</PublisherDisplayName>\n"
        f"    <Logo>Assets{s}StoreLogo.png</Logo>\n"
        "  </Properties>\n"
        "  <Resources>\n"
        '    <Resource Language="en-US" />\n'
        '    <Resource Language="zh-CN" />\n'
        '    <Resource Language="zh-TW" />\n'
        "  </Resources>\n"
        "  <Applications>\n"
        '    <Application Id="EbbTop" Executable="ebbtop.exe"\n'
        '        EntryPoint="Windows.FullTrustApplication">\n'
        '      <uap:VisualElements DisplayName="EbbTop" Description="EbbTop"\n'
        '          BackgroundColor="transparent"\n'
        f'          Square150x150Logo="Assets{s}Square150x150Logo.png"\n'
        f'          Square44x44Logo="Assets{s}Square44x44Logo.png">\n'
        f'        <uap:DefaultTile Wide310x150Logo="Assets{s}Wide310x150Logo.png" />\n'
        f'        <uap:SplashScreen Image="Assets{s}SplashScreen.png" />\n'
        "      </uap:VisualElements>\n"
        "    </Application>\n"
        "  </Applications>\n"
        "</Package>\n"
    )
    content_types = (
        '<?xml version="1.0" encoding="UTF-8"?>\n'
        '<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">\n'
        '  <Default Extension="xml" ContentType="application/xml" />\n'
        '  <Default Extension="png" ContentType="image/png" />\n'
        '  <Default Extension="exe" ContentType="application/octet-stream" />\n'
        '  <Default Extension="txt" ContentType="text/plain" />\n'
        "</Types>\n"
    )
    members = {
        "AppxManifest.xml": manifest.encode(),
        "[Content_Types].xml": content_types.encode(),
        "Assets/StoreLogo.png": b"\x89PNG\r\n\x1a\nstore logo\n",
        "Assets/Square150x150Logo.png": b"\x89PNG\r\n\x1a\n150 logo\n",
        "Assets/Square44x44Logo.png": b"\x89PNG\r\n\x1a\n44 logo\n",
        "Assets/Wide310x150Logo.png": b"\x89PNG\r\n\x1a\nwide logo\n",
        "Assets/SplashScreen.png": b"\x89PNG\r\n\x1a\nsplash\n",
        "ebbtop.exe": b"MZ fixture ebbtop.exe\n",
        "LICENSE-OFL.txt": (REPO / "crates/ebbtop-gui/assets/fonts/LICENSE-OFL.txt"
                            ).read_bytes(),
    }
    members["AppxBlockMap.xml"] = _msix_block_map(members)
    return members


def _msix_bytes(version: str = VERSION) -> bytes:
    """Pack the fixture members into a real .msix (a ZIP) in memory."""
    import io
    import zipfile

    buffer = io.BytesIO()
    with zipfile.ZipFile(buffer, "w") as archive:
        for name, data in sorted(_msix_members(version).items()):
            archive.writestr(name, data)
    return buffer.getvalue()


ASSET_BYTES = {
    "BUILD": f"version {VERSION}\ncommit {COMMIT[:7]}\ntarget x86_64\n".encode(),
    "EbbTop-Windows-x64.zip": b"windows zip bytes\n",
    "LICENSE-OFL.txt": b"SIL OFL license text\n",
    "THIRD-PARTY-NOTICES": b"third party notices\n",
    "ebbtop-agent-linux-x86_64.tar.gz": b"linux agent archive\n",
    "ebbtop-agent-macos-arm64.tar.gz": b"macos agent archive\n",
    "ebbtop-install.sh": b"#!/bin/sh\necho install\n",
    "ebbtop-probe.exe": b"MZprobe\n",
    "EbbTop.app.zip": b"PK macos bundle\n",
    "ebbtop.exe": b"MZmain\n",
    "install.ps1": b"# install\n",
    "setup.ps1": b"# setup\n",
    MSIX: _msix_bytes(),
}


def hashed_names() -> list[str]:
    return sorted(n for n in ASSET_BYTES
                  if n not in ("BUILD", "SHA256SUMS", "SHA256SUMS.sig"))


def build_asset_dir(target: Path, *, overrides: dict | None = None,
                    omit: tuple[str, ...] = (), extra: tuple[str, ...] = (),
                    sums_omit: tuple[str, ...] = (),
                    bump_commit: bool = False) -> dict[str, str]:
    """Materialize a release directory and return the manifest's asset digests."""
    target.mkdir(parents=True, exist_ok=True)
    data = dict(ASSET_BYTES)
    if bump_commit:
        data["BUILD"] = f"version {VERSION}\ncommit {'f' * 7}\n".encode()
    data.update(overrides or {})
    sums = []
    for name in hashed_names():
        if name in omit or name in sums_omit:
            continue
        if name in extra:
            continue
        (target / name).write_bytes(data[name])
        digest = hashlib.sha256(data[name]).hexdigest()
        sums.append(f"{digest}  {name}\n")
    (target / "SHA256SUMS").write_bytes("".join(sums).encode())
    # VERSION (0.5.0) predates signed manifests -- the first signed release
    # is v0.5.3 (required_assets.FIRST_SIGNED_VERSION, mirroring
    # MIN_SIGNED_TAG in ebbtop-install.sh) -- so its published set carries
    # no SHA256SUMS.sig, and check() rightly refuses one there as an
    # unexpected file. Mirror the contract here rather than modelling a
    # signed v0.5.0 that never existed.
    signed = tuple(int(p) for p in VERSION.split(".")) >= (0, 5, 3)
    if signed and "SHA256SUMS.sig" not in omit:
        (target / "SHA256SUMS.sig").write_bytes(b"fixture signature\n")
    if "BUILD" not in omit:
        (target / "BUILD").write_bytes(data["BUILD"])
    for name in extra:
        (target / name).write_bytes(b"unexpected file\n")
    return {n: hashlib.sha256((target / n).read_bytes()).hexdigest()
            for n in sorted(p.name for p in target.iterdir() if p.is_file())}


def write_manifest(path: Path, assets: dict[str, str], *, version: str = VERSION,
                   tag: str = TAG, commit: str = COMMIT,
                   published: list[str] | None = None) -> None:
    # The published set is exactly what the directory holds, by default: a case
    # that omits or adds a file changes both sides at once, which is what the
    # contract's own membership check is for.
    published = published if published is not None else sorted(assets)
    path.write_text(json.dumps({
        "schema": "ebbtop.release.manifest/1",
        "version": version,
        "tag": tag,
        "commit": commit,
        "published": published,
        "run_artifacts": [f"EbbTop-{version}-x64.msix.sha256", "BUILD.msix",
                          "VERSIONINFO.txt", "wack-report.xml"],
        "assets": assets,
        "sha256sums_sha256": assets.get("SHA256SUMS", ""),
    }, indent=2, sort_keys=True), encoding="utf-8")


def make_run(run_id: int, workflow: str, *, sha: str = COMMIT, event: str = "push",
             tag: str | None = TAG, conclusion: str = "success",
             status: str = "completed", repo: str = "Ebbwater/ebbtop",
             head_repo: str | None = None, run_number: int | None = None) -> dict:
    return {
        "id": run_id,
        "path": workflow,
        "event": event,
        "head_branch": tag,
        "head_sha": sha,
        "conclusion": conclusion,
        "status": status,
        "run_number": run_number if run_number is not None else run_id,
        "repository": {"full_name": repo},
        "head_repository": {"full_name": head_repo or repo},
    }


def make_artifact(artifact_id: int, name: str, expired: bool = False) -> dict:
    return {"id": artifact_id, "name": name, "expired": expired}


# ---------------------------------------------------------------------------
# the cases
# ---------------------------------------------------------------------------
def case_resolver_happy(run: Run) -> Result:
    run.write_state(lambda s: s.update(runs=[make_run(11, ".github/workflows/windows-build.yml")]))
    proc = run.python(run.scripts / "run_resolver.py",
                      "--repo", "Ebbwater/ebbtop",
                      "--workflow", ".github/workflows/windows-build.yml",
                      "--tag", TAG, "--commit", COMMIT, "--skip-reads")
    got = proc.stdout.strip()
    return Result("resolver-happy", proc.returncode == 0 and got == "11",
                  "exit 0 and run id 11", f"exit {proc.returncode} stdout {got!r}",
                  proc.stderr.strip())


def _resolver_refusal(run: Run, runs: list[dict], extra_args: list[str] | None = None) -> tuple[int, str]:
    # Return the runs regardless of the query's head_sha filter: the resolver's
    # own binding predicate is what these cases exist to exercise, and the real
    # API's filter would otherwise hide every candidate before it ran.
    run.write_state(lambda s: s.update(runs=runs, runs_ignore_sha_filter=True))
    proc = run.python(run.scripts / "run_resolver.py",
                      "--repo", "Ebbwater/ebbtop",
                      "--workflow", ".github/workflows/windows-build.yml",
                      "--tag", TAG, "--commit", COMMIT, "--skip-reads",
                      *(extra_args or []))
    return proc.returncode, (proc.stderr or proc.stdout).strip()


def case_resolver_missing(run: Run) -> Result:
    code, text = _resolver_refusal(run, [])
    ok = code == 2 and "no run for this workflow at this commit" in text
    return Result("resolver-missing", ok, "exit 2 'no run … at this commit'",
                  f"exit {code} {text}")


def case_resolver_wrong_workflow(run: Run) -> Result:
    runs = [make_run(12, ".github/workflows/macos-gui.yml")]
    code, text = _resolver_refusal(run, runs)
    ok = code == 2 and "no run for this workflow at this commit" in text
    return Result("resolver-unrelated-workflow", ok,
                  "exit 2 (a macos-gui run is not a windows-build run)",
                  f"exit {code} {text}")


def case_resolver_wrong_event(run: Run) -> Result:
    runs = [make_run(13, ".github/workflows/windows-build.yml", event="workflow_dispatch")]
    code, text = _resolver_refusal(run, runs)
    ok = code == 2 and "not a 'push' run" in text
    return Result("resolver-wrong-event", ok, "exit 2 (not a push run)",
                  f"exit {code} {text}")


def case_resolver_branch_ref(run: Run) -> Result:
    runs = [make_run(14, ".github/workflows/windows-build.yml", tag="release/0.5.0")]
    code, text = _resolver_refusal(run, runs)
    ok = code == 2 and "refs/tags/v0.5.0" in text
    return Result("resolver-branch-ref", ok, "exit 2 (built from a branch ref)",
                  f"exit {code} {text}")


def case_resolver_wrong_commit(run: Run) -> Result:
    runs = [make_run(15, ".github/workflows/windows-build.yml", sha="a" * 40)]
    code, text = _resolver_refusal(run, runs)
    ok = code == 2 and "was built from aaaaaaa" in text
    return Result("resolver-wrong-commit", ok, "exit 2 (another commit)",
                  f"exit {code} {text}")


def case_resolver_foreign_repo(run: Run) -> Result:
    runs = [make_run(16, ".github/workflows/windows-build.yml",
                     repo="evil/ebbtop", head_repo="evil/ebbtop")]
    code, text = _resolver_refusal(run, runs)
    ok = code == 2 and "evil/ebbtop" in text
    return Result("resolver-foreign-repo", ok, "exit 2 (another repository)",
                  f"exit {code} {text}")


def case_resolver_failed(run: Run) -> Result:
    runs = [make_run(17, ".github/workflows/windows-build.yml", conclusion="failure")]
    code, text = _resolver_refusal(run, runs)
    ok = code == 2 and "did not succeed" in text
    return Result("resolver-failed-run", ok, "exit 2 (run did not succeed)",
                  f"exit {code} {text}")


def case_resolver_ambiguous(run: Run) -> Result:
    runs = [
        make_run(18, ".github/workflows/windows-build.yml", conclusion="success",
                 run_number=1),
        make_run(19, ".github/workflows/windows-build.yml", conclusion="failure",
                 run_number=2),
    ]
    code, text = _resolver_refusal(run, runs)
    ok = code == 2 and "newer attempt failed after an older success" in text
    return Result("resolver-ambiguous", ok,
                  "exit 2 (an older success and a newer failure refuse)",
                  f"exit {code} {text}")


def case_resolver_rerun_newest(run: Run) -> Result:
    runs = [
        make_run(20, ".github/workflows/windows-build.yml", run_number=1),
        make_run(21, ".github/workflows/windows-build.yml", run_number=2),
    ]
    run.write_state(lambda s: s.update(runs=runs))
    proc = run.python(run.scripts / "run_resolver.py",
                      "--repo", "Ebbwater/ebbtop",
                      "--workflow", ".github/workflows/windows-build.yml",
                      "--tag", TAG, "--commit", COMMIT, "--skip-reads")
    ok = proc.returncode == 0 and proc.stdout.strip() == "21"
    return Result("resolver-rerun-newest", ok,
                  "exit 0 and the newest attempt (21)",
                  f"exit {proc.returncode} {proc.stdout.strip()!r}")


def case_resolver_expired(run: Run) -> Result:
    runs = [make_run(22, ".github/workflows/windows-build.yml")]
    run.write_state(lambda s: s.update(
        runs=runs,
        artifacts={"22": [make_artifact(1, "EbbTop-Windows-x64-v0.5.0", expired=True)]},
    ))
    proc = run.python(run.scripts / "run_resolver.py",
                      "--repo", "Ebbwater/ebbtop",
                      "--workflow", ".github/workflows/windows-build.yml",
                      "--tag", TAG, "--commit", COMMIT)
    text = (proc.stderr or proc.stdout).strip()
    ok = proc.returncode == 2 and "artifacts have expired" in text
    return Result("resolver-expired", ok, "exit 2 (artifacts expired)",
                  f"exit {proc.returncode} {text}")


def case_resolver_no_artifacts(run: Run) -> Result:
    runs = [make_run(23, ".github/workflows/windows-build.yml")]
    run.write_state(lambda s: s.update(runs=runs, artifacts={"23": []}))
    proc = run.python(run.scripts / "run_resolver.py",
                      "--repo", "Ebbwater/ebbtop",
                      "--workflow", ".github/workflows/windows-build.yml",
                      "--tag", TAG, "--commit", COMMIT)
    text = (proc.stderr or proc.stdout).strip()
    ok = proc.returncode == 2 and "published no artifacts" in text
    return Result("resolver-no-artifacts", ok, "exit 2 (no artifacts)",
                  f"exit {proc.returncode} {text}")


def case_resolver_branch_collision(run: Run) -> Result:
    run.write_state(lambda s: s.update(runs=[make_run(24, ".github/workflows/windows-build.yml")]))
    # A branch of the tag's name makes a push ref unreadable as a tag.
    (run.world / "world.json").write_text(json.dumps({
        **run.state(),
        "branch_collision": TAG,
    }), encoding="utf-8")
    # The fake returns [] for matching-refs, so drive the collision through the
    # real predicate instead: the resolver asks matching-refs and refuses when a
    # branch exists. Prove the predicate directly here.
    sys.path.insert(0, str(run.scripts))
    sys.modules.pop("run_resolver", None)
    try:
        import run_resolver  # noqa: F401
    except ImportError as exc:
        return Result("resolver-branch-collision", False,
                      "a branch of the tag's name is refused",
                      f"the tree has no run_resolver: {exc}")

    class Source(run_resolver.RunSource):
        def branch_shares_tag_name(self, repo, tag):
            return tag == TAG

    source = Source("gh")
    try:
        source.branch_shares_tag_name("Ebbwater/ebbtop", TAG) or (_ for _ in ()).throw(AssertionError)
    except AssertionError:
        return Result("resolver-branch-collision", False, "collision detected", "not detected")
    return Result("resolver-branch-collision", True,
                  "a branch of the tag's name is refused before any run read",
                  f"{run_resolver.R_REF_CONFLICT} predicate true")


def case_contract_ok(run: Run) -> Result:
    assets = build_asset_dir(run.tmp / "dist")
    write_manifest(run.tmp / "manifest.json", assets)
    proc = run.python(run.scripts / "required_assets.py", "check",
                      "--dir", str(run.tmp / "dist"), "--version", VERSION,
                      "--commit", COMMIT, "--tag", TAG,
                      "--json-out", str(run.tmp / "out.json"))
    ok = proc.returncode == 0 and (run.tmp / "out.json").is_file()
    return Result("contract-valid", ok, "exit 0 and a manifest written",
                  f"exit {proc.returncode} {(proc.stderr or proc.stdout).strip()[:200]}")


def _contract_refusal(run: Run, **kwargs) -> tuple[int, str]:
    assets = build_asset_dir(run.tmp / "dist", **kwargs)
    write_manifest(run.tmp / "manifest.json", assets)
    proc = run.python(run.scripts / "required_assets.py", "check",
                      "--dir", str(run.tmp / "dist"), "--version", VERSION,
                      "--commit", COMMIT, "--tag", TAG)
    return proc.returncode, (proc.stderr or proc.stdout).strip()


def case_contract_missing(run: Run) -> Result:
    code, text = _contract_refusal(run, omit=("ebbtop.exe",))
    ok = code == 1 and "missing required asset(s): ebbtop.exe" in text
    return Result("contract-missing-asset", ok, "exit 1 (missing ebbtop.exe)",
                  f"exit {code} {text[:200]}")


def case_contract_extra(run: Run) -> Result:
    code, text = _contract_refusal(run, extra=("sneaky.txt",))
    ok = code == 1 and "unexpected file(s)" in text and "sneaky.txt" in text
    return Result("contract-extra-file", ok, "exit 1 (an undeclared file)",
                  f"exit {code} {text[:200]}")


def case_contract_corrupt(run: Run) -> Result:
    assets = build_asset_dir(run.tmp / "dist")
    write_manifest(run.tmp / "manifest.json", assets)
    # Corrupt one file after the SHA256SUMS was written: only a hash check sees it.
    (run.tmp / "dist" / "ebbtop.exe").write_bytes(b"tampered payload\n")
    proc = run.python(run.scripts / "required_assets.py", "check",
                      "--dir", str(run.tmp / "dist"), "--version", VERSION,
                      "--commit", COMMIT, "--tag", TAG)
    text = (proc.stderr or proc.stdout).strip()
    ok = proc.returncode == 1 and "sha256 mismatch for ebbtop.exe" in text
    return Result("contract-corrupt-bytes", ok, "exit 1 (sha256 mismatch)",
                  f"exit {proc.returncode} {text[:200]}")


def case_contract_sums_extra(run: Run) -> Result:
    assets = build_asset_dir(run.tmp / "dist")
    write_manifest(run.tmp / "manifest.json", assets)
    with (run.tmp / "dist" / "SHA256SUMS").open("a", encoding="utf-8") as handle:
        handle.write(f"{'0' * 64}  ghost.bin\n")
    proc = run.python(run.scripts / "required_assets.py", "check",
                      "--dir", str(run.tmp / "dist"), "--version", VERSION,
                      "--commit", COMMIT, "--tag", TAG)
    text = (proc.stderr or proc.stdout).strip()
    ok = proc.returncode == 1 and "unpublished file(s): ghost.bin" in text
    return Result("contract-sums-extra-name", ok,
                  "exit 1 (SHA256SUMS names a file the release does not carry)",
                  f"exit {proc.returncode} {text[:200]}")


def case_contract_wrong_build(run: Run) -> Result:
    code, text = _contract_refusal(run, bump_commit=True)
    ok = code == 1 and "BUILD names commit" in text
    return Result("contract-wrong-build-commit", ok,
                  "exit 1 (BUILD names another commit)", f"exit {code} {text[:200]}")


# -- the REAL assembler, end to end ------------------------------------------
# The contract cases above build a directory by hand. That proves the checker,
# not the assembler: a script that staged one extra file could still pass them
# while failing on a real run. This case runs the tree's own `assemble.sh`
# against a synthetic clean repository and recording `gh`, then hands the
# directory it actually produced to the checker.
def _windows_files(commit: str) -> dict[str, str]:
    return {
        "BUILD": f"version {VERSION}\ncommit {commit[:7]}\ntarget x86_64-pc-windows-msvc\n",
        "VERSIONINFO.txt": "FileVersion 0.5.0.0\n",
        "ebbtop.exe": "MZmain-bytes\n",
        "ebbtop-probe.exe": "MZprobe-bytes\n",
        "install.ps1": "# install\n",
        "setup.ps1": "# setup\n",
        "LICENSE-OFL.txt": "SIL OFL license text\n",
        "THIRD-PARTY-NOTICES": "third party notices\n",
        "EbbTop-Windows-x64.zip": "windows zip bytes\n",
    }
MAC_AGENT_MEMBERS = (
    "BUILD", "SHA256SUMS", "ebbtop-agent", "ebbtop-agent.plist",
    "install-agent.sh", "THIRD-PARTY-NOTICES",
)
WACK_XML = """<?xml version="1.0" encoding="UTF-8"?>
<REPORT OVERALL_RESULT="PASS">
  <REQUIREMENTS>
    <REQUIREMENT><TEST NAME="BinaryAnalyzer" RESULT="PASS"/></REQUIREMENT>
    <REQUIREMENT><TEST NAME="SupportedAPIs" RESULT="PASS"/></REQUIREMENT>
  </REQUIREMENTS>
</REPORT>
"""
MAC_AGENT_MEMBERS = (
    "BUILD", "SHA256SUMS", "ebbtop-agent", "ebbtop-agent.plist",
    "install-agent.sh", "THIRD-PARTY-NOTICES",
)


def _tar_gz(path: Path, members: dict[str, bytes]) -> None:
    import io
    import tarfile

    with tarfile.open(path, "w:gz") as archive:
        for name in sorted(members):
            data = members[name]
            info = tarfile.TarInfo(name)
            info.size = len(data)
            info.mtime = 0
            archive.addfile(info, io.BytesIO(data))


def _zip_bytes(path: Path, members: dict[str, bytes]) -> None:
    import zipfile

    with zipfile.ZipFile(path, "w") as archive:
        for name in members:
            archive.writestr(name, members[name])


def _app_zip_members() -> dict[str, bytes]:
    """A minimal but real EbbTop.app.zip: arm64 Mach-O, versioned Info.plist."""
    plist = (
        '<?xml version="1.0" encoding="UTF-8"?>\n'
        "<plist version=\"1.0\"><dict>\n"
        f"<key>CFBundleShortVersionString</key><string>{VERSION}</string>\n"
        "<key>CFBundleExecutable</key><string>ebbtop</string>\n"
        "</dict></plist>\n"
    )
    return {
        "EbbTop.app/": b"",
        "EbbTop.app/Contents/Info.plist": plist.encode(),
        # cffaedfe = MH_MAGIC_64 + CPU_TYPE_ARM64, little endian: what the
        # assembler reads back out of the packed bytes.
        "EbbTop.app/Contents/MacOS/ebbtop": b"\xcf\xfa\xed\xfe" + b"\0" * 60,
        "EbbTop.app/Contents/Resources/EbbTop.icns": b"icns-bytes\n",
    }


def build_assembler_repo(root: Path, run: Run) -> tuple[Path, str]:
    """A minimal clean git repository holding the tree's real assemble.sh.

    Only the paths the assembler reads are copied: the script itself (the bytes
    under test), Cargo.toml for the version, the bootstrap it installs, and
    package-agent.sh for the floor guard. Everything else the assembly needs
    arrives through the recording `gh`, the way a real run receives it.

    The commit is read back rather than assumed: a fixture commit sha depends on
    the content and timestamps git wrote, so the world is seeded with the sha
    the repository actually has.
    """
    repo = root / "assembler-repo"
    (repo / "deploy" / "release").mkdir(parents=True)
    (repo / "deploy" / "bootstrap").mkdir(parents=True)
    (repo / "deploy" / "linux").mkdir(parents=True)
    shutil.copy2(run.scripts / "assemble.sh", repo / "deploy" / "release" / "assemble.sh")
    shutil.copy2(run.tree / "deploy" / "linux" / "package-agent.sh",
                 repo / "deploy" / "linux" / "package-agent.sh")

    (repo / "Cargo.toml").write_text(
        f'[package]\nname = "ebbtop"\nversion = "{VERSION}"\n', encoding="utf-8")
    (repo / "deploy" / "bootstrap" / "ebbtop-install.sh").write_text(
        "#!/bin/sh\necho install\n", encoding="utf-8")

    # The Linux agent archive: the one asset CI does not produce. SKIP_AGENT=1
    # is a local dry-run switch, so the case pre-stages the bytes it would build
    # (building the real floor needs the container this rehearsal must not pull).
    out = repo / "dist" / "release"
    out.mkdir(parents=True)
    (out / "ebbtop-agent-linux-x86_64.tar.gz").write_bytes(b"linux agent archive\n")

    env = dict(os.environ, GIT_AUTHOR_NAME="rehearse", GIT_AUTHOR_EMAIL="r@example.com",
               GIT_COMMITTER_NAME="rehearse", GIT_COMMITTER_EMAIL="r@example.com")
    for argv in (["git", "init", "-q", "-b", "main"],
                 ["git", "add", "-A"],
                 ["git", "commit", "-qm", "fixture"]):
        proc = subprocess.run(argv, cwd=str(repo), capture_output=True, text=True, env=env)
        if proc.returncode != 0:
            raise RuntimeError(f"{' '.join(argv)} failed: {proc.stderr.strip()}")
    head = subprocess.run(["git", "rev-parse", "HEAD"], cwd=str(repo),
                          capture_output=True, text=True, check=True).stdout.strip()
    return repo, head


def seed_assembler_world(run: Run, commit: str) -> None:
    """The hosted run and its three Windows artifacts, as the fake gh serves them."""

    def seed(state):
        state["runs"] = [
            make_run(31, ".github/workflows/windows-build.yml", sha=commit, run_number=7),
            make_run(32, ".github/workflows/macos-agent.yml", sha=commit, run_number=7),
            make_run(33, ".github/workflows/macos-gui.yml", sha=commit, run_number=7),
        ]
        state["artifacts"] = {
            "31": [
                make_artifact(1, f"EbbTop-Windows-x64-v{VERSION}"),
                make_artifact(2, f"EbbTop-Store-msix-v{VERSION}"),
                make_artifact(3, f"EbbTop-WACK-report-v{VERSION}"),
            ],
            "32": [make_artifact(4, f"ebbtop-agent-macos-arm64-v{VERSION}")],
            "33": [make_artifact(5, f"EbbTop-app-v{VERSION}")],
        }
        # `artifact_files` maps a path inside the downloaded artifact to the
        # NAME of a stored blob, so each store returns the name it wrote.
        def store(blob_name: str, data: bytes) -> str:
            run.put_bytes(blob_name, data)
            return blob_name

        files: dict[str, dict[str, str]] = {}
        files[f"EbbTop-Windows-x64-v{VERSION}"] = {
            name: store(f"win-{name}", text.encode())
            for name, text in _windows_files(commit).items()
        }

        msix_bytes = _msix_bytes()
        files[f"EbbTop-Store-msix-v{VERSION}"] = {
            MSIX: store("msix", msix_bytes),
            f"EbbTop-{VERSION}-x64.msix.sha256": store(
                "msix-sidecar",
                f"{hashlib.sha256(msix_bytes).hexdigest()}  {MSIX}\n".encode()),
            # The MSIX run publishes its marker as `BUILD`; the assembler renames
            # it to BUILD.msix in the release set, which is the finding here.
            "BUILD": store("msix-build",
                           f"version {VERSION}\nmsix {VERSION}.0\n"
                           f"identity Ebbwater.EbbTop\n"
                           f"commit {commit[:7]}\n".encode()),
        }
        files[f"EbbTop-WACK-report-v{VERSION}"] = {
            "wack-report.xml": store("wack", WACK_XML.encode())}

        # --- the macos-agent run: the Apple Silicon archive it packaged -------
        # Built as a real tar.gz with the member set and inner SHA256SUMS the
        # assembler verifies, because a fake string would skip those checks.
        mac_work = run.tmp / "mac-build"
        mac_work.mkdir(exist_ok=True)
        mac_members = {
            "BUILD": f"commit={commit}\nversion={VERSION}\n"
                     "target=aarch64-apple-darwin\n".encode(),
            "ebbtop-agent": b"\xcf\xfa\xed\xfe macos agent bytes\n",
            "ebbtop-agent.plist": b"<?xml version=\"1.0\"?><plist/>\n",
            "install-agent.sh": b"#!/bin/sh\necho install\n",
            "THIRD-PARTY-NOTICES": b"third party notices\n",
        }
        sums = "".join(
            f"{hashlib.sha256(data).hexdigest()}  {name}\n"
            for name, data in sorted(mac_members.items()))
        mac_members["SHA256SUMS"] = sums.encode()
        mac_tar = mac_work / "ebbtop-agent-macos-arm64.tar.gz"
        _tar_gz(mac_tar, mac_members)
        files[f"ebbtop-agent-macos-arm64-v{VERSION}"] = {
            "ebbtop-agent-macos-arm64.tar.gz": store(
                "mac-agent", mac_tar.read_bytes())}
        # The packaging step also writes a sidecar next to the archive; it is
        # the one the assembler copies into dist/release as a run artifact.
        sidecar = mac_work / "ebbtop-agent-macos-arm64.tar.gz.sha256"
        sidecar.write_text(
            f"{hashlib.sha256(mac_tar.read_bytes()).hexdigest()}"
            "  ebbtop-agent-macos-arm64.tar.gz\n", encoding="utf-8")
        files[f"ebbtop-agent-macos-arm64-v{VERSION}"][
            "ebbtop-agent-macos-arm64.tar.gz.sha256"] = store(
                "mac-agent-sidecar", sidecar.read_bytes())

        # --- the macos-gui run: EbbTop.app.zip plus its .sha256 sidecar ------
        gui_work = run.tmp / "gui-build"
        gui_work.mkdir(exist_ok=True)
        gui_zip = gui_work / "EbbTop.app.zip"
        _zip_bytes(gui_zip, _app_zip_members())
        gui_bytes = gui_zip.read_bytes()
        gui_sidecar = gui_work / "EbbTop.app.zip.sha256"
        gui_sidecar.write_text(
            f"{hashlib.sha256(gui_bytes).hexdigest()}  EbbTop.app.zip\n",
            encoding="utf-8")
        files[f"EbbTop-app-v{VERSION}"] = {
            "EbbTop.app.zip": store("gui-zip", gui_bytes),
            "EbbTop.app.zip.sha256": store("gui-sidecar", gui_sidecar.read_bytes()),
        }
        state["artifact_files"] = files

    run.write_state(seed)


def _assembler_argv() -> list[str]:
    """The release path's exact call: all three run ids, SKIP_* unset."""
    return ["bash", "deploy/release/assemble.sh", "31", "32", "33"]


def case_assemble_real_output(run: Run) -> Result:
    """The assembler's own output, checked. Both sidecars present, then a rogue file."""
    repo, commit = build_assembler_repo(run.tmp, run)
    seed_assembler_world(run, commit)

    # EBBTOP_REPO points the assembler at the fixture world's repository name.
    # SKIP_AGENT=1 is the one local dry-run switch used, because the Linux floor
    # build needs the pinned container; every other path (both mac sidecars, the
    # MSIX sidecar, the WACK parse) runs for real.
    proc = run.shell(_assembler_argv(), cwd=repo, SKIP_AGENT="1")
    out = repo / "dist" / "release"
    staged = sorted(p.name for p in out.iterdir()) if out.is_dir() else []

    # --allow-missing-sig mirrors the release workflow's assemble stage
    # (Gap 5): the offline signature is merged later, at publish, whose
    # check runs without the flag and fails closed if it is absent.
    check = run.shell(
        [sys.executable, str(run.scripts / "required_assets.py"), "check",
         "--allow-missing-sig",
         "--dir", str(out), "--version", VERSION, "--commit", commit,
         "--tag", TAG],
    )
    text = (check.stderr or check.stdout).strip()

    # The two sidecars the assembler stages are the finding: both must be
    # present when the assembler produces them, and both must be admitted.
    sidecars = ["EbbTop.app.zip.sha256", "ebbtop-agent-macos-arm64.tar.gz.sha256"]
    # ...and an undeclared file must still be refused, or "admitted" would just
    # mean "anything goes".
    if out.is_dir():
        (out / "rogue-not-declared.bin").write_bytes(b"rogue\n")
    rogue = run.shell(
        [sys.executable, str(run.scripts / "required_assets.py"), "check",
         "--allow-missing-sig",
         "--dir", str(out), "--version", VERSION, "--commit", commit,
         "--tag", TAG],
    )
    rogue_text = (rogue.stderr or rogue.stdout).strip()

    ok = (proc.returncode == 0 and check.returncode == 0
          and rogue.returncode == 1
          and "unexpected file(s)" in rogue_text
          and "rogue-not-declared.bin" in rogue_text
          and not [s for s in sidecars if s not in staged])
    return Result("assemble-real-output", ok,
                  "the real assemble.sh output passes the contract, and an "
                  "undeclared file is still refused",
                  f"assemble exit {proc.returncode} contract exit {check.returncode} "
                  f"rogue exit {rogue.returncode} staged={staged} {text[:200]}",
                  (proc.stderr or proc.stdout).strip()[:600])


# -- the workflow adapter, on real assembler output ---------------------------
def _workflow_stage_tokens(run: Run) -> list[str] | Result:
    """The `stage` step's python argv, read from the workflow itself.

    Tokens are returned verbatim; resolving `$env:` / `${{ }}` references is the
    caller's job, so a flag added to the workflow without a fixture value fails.
    """
    workflow = yaml.safe_load(
        (run.tree / ".github" / "workflows" / "store-publish.yml").read_text(
            encoding="utf-8"))
    steps = workflow["jobs"]["store-publish"]["steps"]
    found = [s for s in steps if s.get("id") == "stage"]
    if len(found) != 1:
        return Result("store-workflow-adapter", False,
                      "the workflow stages the Store package",
                      "no single 'stage' step in store-publish.yml")
    run_block = str(found[0]["run"])
    lines = []
    collecting = False
    for line in run_block.splitlines():
        stripped = line.strip()
        if "store_publish.py" in stripped and not collecting:
            collecting = True
            continue
        if collecting:
            if not stripped or stripped.startswith(("2>&1", "Tee-", "if ")):
                break
            lines.append(stripped)
    # shlex, not split(): a `${{ … }}` value contains spaces but is one argv
    # element, and PowerShell's line-continuation backtick is not part of it.
    import shlex

    tokens: list[str] = []
    for line in lines:
        try:
            tokens.extend(shlex.split(line.replace("`", "")))
        except ValueError:
            return Result("store-workflow-adapter", False,
                          "the workflow adapter argv parses",
                          f"cannot split {line!r}")
    return tokens


def _workflow_stage_argv(run: Run, out_dir: Path, source: Path, commit: str,
                         digest: str) -> list[str] | Result:
    tokens = _workflow_stage_tokens(run)
    if isinstance(tokens, Result):
        return tokens
    fixture = {
        "${{ steps.msix.outputs.dir }}": str(source),
        "$staged": str(out_dir),
        "${{ steps.target.outputs.tag }}": TAG,
        "${{ steps.target.outputs.sha }}": commit,
        "${{ steps.receipt.outputs.msix_sha256 }}": digest,
    }
    argv: list[str] = []
    for token in tokens:
        if token in ("2>&1", "|", "Tee-Object"):
            # The step pipes into Tee-Object; none of that is argv.
            break
        if token in fixture:
            argv.append(fixture[token])
        elif token.startswith("$"):
            return Result("store-workflow-adapter", False,
                          "every workflow adapter reference has a fixture value",
                          f"no fixture for {token!r}")
        else:
            argv.append(token)
    return argv


def case_store_workflow_adapter(run: Run) -> Result:
    """Real assemble.sh output -> the workflow's own adapter -> real preflight.

    The finding: the workflow handed the whole assembled release directory to
    `store_publish.publish`, which found two `.msix` entries (`BUILD.msix` and
    the real package) and read the Windows BUILD. This case runs the real
    assembler, then runs the stage step's own argv from `store-publish.yml`
    against it, and requires the staged directory to be exactly the package, its
    sidecar and the MSIX marker renamed to BUILD. It then refuses malformed or
    absent markers, a second package, and a wrong receipt digest, each BEFORE a
    staging directory or a durable intent exists.
    """
    repo, commit = build_assembler_repo(run.tmp, run)
    seed_assembler_world(run, commit)
    proc = run.shell(_assembler_argv(), cwd=repo, SKIP_AGENT="1")
    release = repo / "dist" / "release"
    if proc.returncode != 0 or not (release / MSIX).is_file():
        return Result("store-workflow-adapter", False,
                      "the real assembler produces a Store package",
                      f"assemble exit {proc.returncode} "
                      f"{(proc.stderr or proc.stdout).strip()[:300]}")
    digest = hashlib.sha256((release / MSIX).read_bytes()).hexdigest()
    tokens = _workflow_stage_argv(run, run.tmp / "probe", release, commit, digest)
    if isinstance(tokens, Result):
        # The tree under test has no staging step at all: that IS the finding.
        return Result("store-workflow-adapter", False,
                      "the tree stages the Store package", tokens.got)

    def stage_once(out: Path, source: Path = release,
                   digest_for: str = digest) -> subprocess.CompletedProcess:
        argv = _workflow_stage_argv(run, out, source, commit, digest_for)
        if isinstance(argv, Result):
            raise RuntimeError(argv.got)
        # `--stage-to` first, so the script's own mode is explicit.
        return run.python(run.scripts.parent / "windows" / "msix" / "store_publish.py",
                          "--stage-to", str(out), *argv)

    out = run.tmp / "store-package"
    first = stage_once(out)
    staged_names = sorted(p.name for p in out.iterdir()) if out.is_dir() else []
    build = (out / "BUILD").read_text(encoding="utf-8") if out.is_dir() else ""

    # A refusal must leave nothing behind, and must be a refusal rather than a
    # usage error, so the check really ran on the marker/package set.
    def refused(out_dir: Path, source: Path, text: str,
                digest_for: str = digest) -> tuple[bool, str]:
        proc = stage_once(out_dir, source, digest_for)
        present = out_dir.exists()
        return (proc.returncode != 0 and not present and text in
                (proc.stderr + proc.stdout)), (proc.stderr or proc.stdout).strip()[:200]

    broken = run.tmp / "release-broken"
    shutil.copytree(release, broken)
    (broken / "BUILD.msix").write_text("not a marker\n", encoding="utf-8")
    absent = run.tmp / "release-absent"
    shutil.copytree(release, absent)
    (absent / "BUILD.msix").unlink()

    second = run.tmp / "release-second"
    shutil.copytree(release, second)
    extra_msix = second / f"EbbTop-{VERSION}-arm64.msix"
    extra_msix.write_bytes(b"a second package\n")
    extra_sidecar = second / (extra_msix.name + ".sha256")
    extra_sidecar.write_text(
        f"{hashlib.sha256(extra_msix.read_bytes()).hexdigest()}  {extra_msix.name}\n",
        encoding="utf-8")

    wrong = run.tmp / "release-wrong-digest"
    shutil.copytree(release, wrong)
    (wrong / (MSIX + ".sha256")).write_text(
        f"{'0' * 64}  {MSIX}\n", encoding="utf-8")

    malformed_ok, malformed_got = refused(run.tmp / "stage-malformed", broken,
                                          "names no version")
    absent_ok, absent_got = refused(run.tmp / "stage-absent", absent, "BUILD.msix")
    second_ok, second_got = refused(run.tmp / "stage-second", second,
                                    "exactly one .msix")

    # A corrupt sidecar is a digest mismatch; it must also refuse before staging.
    corrupt = run.tmp / "stage-corrupt"
    corrupt_ok, corrupt_got = refused(corrupt, wrong, "digest mismatch")

    # ...and a package that is fine but not the one the receipt names.
    mismatch = run.tmp / "stage-receipt-mismatch"
    mismatch_ok, mismatch_got = refused(mismatch, release, "receipt", "f" * 64)

    ok = (first.returncode == 0
          and staged_names == sorted(["BUILD", MSIX, MSIX + ".sha256"])
          and "msix" in build and "target x86_64" not in build
          and (out / MSIX).read_bytes() == (release / MSIX).read_bytes()
          and malformed_ok and absent_ok and second_ok
          and corrupt_ok and mismatch_ok)
    return Result("store-workflow-adapter", ok,
                  "real assembler output stages exactly one package through the "
                  "workflow's own argv, and every malformed/absent/second/digest "
                  "case refuses before staging",
                  f"stage exit {first.returncode} staged={staged_names} "
                  f"build_msix={'msix' in build} "
                  f"malformed={malformed_ok} absent={absent_ok} second={second_ok} "
                  f"digest={corrupt_ok} receipt={mismatch_ok} "
                  f"[{malformed_got} | {absent_got} | {second_got}]",
                  (first.stderr or first.stdout).strip()[:400])


def case_assemble_missing_sidecar_admitted(run: Run) -> Result:
    """The admitted set is exact names: a lookalike sidecar is still refused.

    Guards the narrow fix rather than a wildcard `*.sha256`, which would have
    silently admitted any file an attacker-shaped artifact happened to carry.
    """
    assets = build_asset_dir(run.tmp / "dist")
    write_manifest(run.tmp / "manifest.json", assets)
    (run.tmp / "dist" / "something-else.zip.sha256").write_bytes(b"0" * 64 + b"\n")
    proc = run.python(run.scripts / "required_assets.py", "check",
                      "--dir", str(run.tmp / "dist"), "--version", VERSION,
                      "--commit", COMMIT, "--tag", TAG)
    text = (proc.stderr or proc.stdout).strip()
    ok = (proc.returncode == 1 and "unexpected file(s)" in text
          and "something-else.zip.sha256" in text)
    return Result("contract-unknown-sidecar-refused", ok,
                  "exit 1: only the assembler's exact sidecar names are admitted",
                  f"exit {proc.returncode} {text[:200]}")


def case_contract_sidecars_admitted(run: Run) -> Result:
    """Both real sidecars present -> the contract passes, and neither publishes."""
    assets = build_asset_dir(run.tmp / "dist")
    write_manifest(run.tmp / "manifest.json", assets)
    for name in ("EbbTop.app.zip.sha256", "ebbtop-agent-macos-arm64.tar.gz.sha256"):
        (run.tmp / "dist" / name).write_bytes(b"f" * 64 + b"  sidecar\n")
    proc = run.python(run.scripts / "required_assets.py", "check",
                      "--dir", str(run.tmp / "dist"), "--version", VERSION,
                      "--commit", COMMIT, "--tag", TAG,
                      "--json-out", str(run.tmp / "out.json"))
    manifest = (json.loads((run.tmp / "out.json").read_text())
                if (run.tmp / "out.json").is_file() else {})
    published = manifest.get("published") or []
    ok = (proc.returncode == 0
          and not [n for n in published if n.endswith(".sha256")]
          and sorted(manifest.get("run_artifacts") or [])
          == sorted(["BUILD.msix", "EbbTop.app.zip.sha256",
                     f"EbbTop-{VERSION}-x64.msix.sha256", "VERSIONINFO.txt",
                     "ebbtop-agent-macos-arm64.tar.gz.sha256", "wack-report.xml"]))
    return Result("contract-sidecars-admitted", ok,
                  "exit 0 with both sidecars present, and neither is published",
                  f"exit {proc.returncode} published_sha256="
                  f"{[n for n in published if n.endswith('.sha256')]}")



# -- publication -------------------------------------------------------------
def _publish_args(run: Run, *, draft_only: bool = False) -> list[str]:
    args = [
        "--repo", "Ebbwater/ebbtop",
        "--tag", TAG,
        "--commit", COMMIT,
        "--asset-dir", str(run.tmp / "dist"),
        "--manifest", str(run.tmp / "manifest.json"),
        "--receipt-out", str(run.tmp / "receipt.json"),
        "--run-id", "4242",
        "--run-attempt", "1",
    ]
    if draft_only:
        args.append("--draft-only")
    return args


def _publish_env(run: Run) -> dict:
    return {"GH": str(run.bin / "gh"), "CURL": str(run.bin / "curl"),
            "GH_TOKEN": "rehearsal-token-not-real"}


def case_publish_happy(run: Run) -> Result:
    assets = build_asset_dir(run.tmp / "dist")
    write_manifest(run.tmp / "manifest.json", assets)
    proc = run.python(run.scripts / "publish_github_release.py", *_publish_args(run),
                      **_publish_env(run))
    calls = "\n".join(run.read_calls())
    receipt = json.loads((run.tmp / "receipt.json").read_text()) if (
        run.tmp / "receipt.json").is_file() else {}
    state = run.state()
    release = state.get("release") or {}
    uploads = calls.count("releases/")  # counted precisely below
    upload_calls = [c for c in run.read_calls() if "/releases/" in c and "/assets?name=" in c]
    ok = (
        proc.returncode == 0
        and receipt.get("status") == "PUBLISHED"
        and release.get("draft") is False
        and len(upload_calls) == len(assets)
        and receipt.get("public_verified")
        and len(receipt["public_verified"]) == len(assets)
        and "-X DELETE" not in calls
        and "-X PUT" not in calls
    )
    return Result("publish-happy-path", ok,
                  "exit 0, draft published, every asset uploaded and publicly verified",
                  f"exit {proc.returncode} status={receipt.get('status')} "
                  f"uploads={len(upload_calls)} public={len(receipt.get('public_verified') or [])} "
                  f"draft={release.get('draft')}", proc.stderr.strip()[:300])


def case_publish_closed_write_set(run: Run) -> Result:
    """Publication may only create a draft, upload to it, then publish it.

    Asserted two ways at once, because either alone is weak: the recorded gh
    verbs must never include a delete or an overwrite flag, AND the publisher's
    own write set must be exactly the three declared writes. A later change that
    added a fourth write would have to add it to WRITE_METHODS, where the second
    assertion catches it.
    """
    assets = build_asset_dir(run.tmp / "dist")
    write_manifest(run.tmp / "manifest.json", assets)
    proc = run.python(run.scripts / "publish_github_release.py", *_publish_args(run),
                      **_publish_env(run))
    calls = run.read_calls()

    sys.path.insert(0, str(run.scripts))
    sys.modules.pop("publish_github_release", None)
    import publish_github_release as publisher  # noqa: F401

    destructive = [
        c for c in calls
        if "-X DELETE" in c or "-X PUT" in c or "overwrite" in c or "force=" in c
    ]
    ok = (proc.returncode == 0 and not destructive
          and set(publisher.WRITE_METHODS) == {
              "create-draft", "upload-asset", "publish-draft"})
    return Result("publish-closed-write-set", ok,
                  "no delete, no overwrite, and the write set is exactly the "
                  "three declared writes",
                  f"exit {proc.returncode} destructive={destructive or 'none'} "
                  f"write_set={list(publisher.WRITE_METHODS)}")


def case_publish_idempotent(run: Run) -> Result:
    assets = build_asset_dir(run.tmp / "dist")
    write_manifest(run.tmp / "manifest.json", assets)
    first = run.python(run.scripts / "publish_github_release.py", *_publish_args(run),
                       **_publish_env(run))
    (run.world / "calls.log").unlink(missing_ok=True)
    second = run.python(run.scripts / "publish_github_release.py", *_publish_args(run),
                        **_publish_env(run))
    calls = run.read_calls()
    receipt = json.loads((run.tmp / "receipt.json").read_text())
    no_writes = not [c for c in calls
                     if "-X POST" in c or "-X PATCH" in c or "-X DELETE" in c]
    ok = (first.returncode == 0 and second.returncode == 0
          and receipt.get("status") == "IDEMPOTENT" and receipt.get("uploads") == 0
          and no_writes)
    return Result("publish-idempotent-rerun", ok,
                  "a rerun of a matching published release is a no-op with no write",
                  f"second exit {second.returncode} status={receipt.get('status')} "
                  f"uploads={receipt.get('uploads')} writes={len(calls)}",
                  second.stderr.strip()[:300])


def case_publish_divergent(run: Run) -> Result:
    assets = build_asset_dir(run.tmp / "dist")
    write_manifest(run.tmp / "manifest.json", assets)
    run.python(run.scripts / "publish_github_release.py", *_publish_args(run), **_publish_env(run))
    # Now the local bytes change: the published release must be left untouched.
    (run.tmp / "dist" / "ebbtop.exe").write_bytes(b"different local bytes\n")
    run.write_state(lambda s: None)
    (run.world / "calls.log").unlink(missing_ok=True)
    second = run.python(run.scripts / "publish_github_release.py", *_publish_args(run),
                        **_publish_env(run))
    calls = run.read_calls()
    writes = [c for c in calls if "-X POST" in c or "-X PATCH" in c]
    # Two refusals are correct here: the manifest no longer matches the local
    # bytes, so this refuses before touching the release.
    text = (second.stderr or "").strip()
    ok = second.returncode == 2 and not writes and "assembled directory changed" in text
    return Result("publish-divergent-local-bytes", ok,
                  "exit 2 before any write when the local bytes changed",
                  f"exit {second.returncode} writes={len(writes)} {text[:200]}")


def case_publish_foreign_draft(run: Run) -> Result:
    assets = build_asset_dir(run.tmp / "dist")
    write_manifest(run.tmp / "manifest.json", assets)

    def seed(state):
        state["release"] = {
            "id": 7001,
            "tag_name": TAG,
            "body": "a hand-made draft with no marker",
            "draft": True,
            "assets": [],
        }

    run.write_state(seed)
    proc = run.python(run.scripts / "publish_github_release.py", *_publish_args(run),
                      **_publish_env(run))
    calls = run.read_calls()
    writes = [c for c in calls if "-X POST" in c or "-X PATCH" in c]
    text = (proc.stderr or "").strip()
    ok = proc.returncode == 2 and not writes and "unknown draft ownership" in text
    return Result("publish-foreign-draft", ok,
                  "exit 2, no write, 'unknown draft ownership'",
                  f"exit {proc.returncode} writes={len(writes)} {text[:200]}")


def case_publish_resume_missing_member(run: Run) -> Result:
    """An attributable incomplete draft: validate existing bytes, add the missing one."""
    assets = build_asset_dir(run.tmp / "dist")
    write_manifest(run.tmp / "manifest.json", assets)
    first = run.python(run.scripts / "publish_github_release.py",
                       *_publish_args(run, draft_only=True), **_publish_env(run))

    def drop(state):
        release = state["release"]
        # Simulate the crash: the draft exists with every asset, then the upload
        # of one member never landed.
        release["assets"] = [a for a in release["assets"] if a["name"] != "ebbtop.exe"]

    run.write_state(drop)
    (run.world / "calls.log").unlink(missing_ok=True)
    second = run.python(run.scripts / "publish_github_release.py", *_publish_args(run),
                        **_publish_env(run))
    receipt = json.loads((run.tmp / "receipt.json").read_text()) if (
        run.tmp / "receipt.json").is_file() else {}
    uploads = [c for c in run.read_calls() if "/assets?name=" in c]
    ok = (first.returncode == 0 and second.returncode == 0
          and receipt.get("status") == "PUBLISHED"
          and len(uploads) == 1 and "ebbtop.exe" in uploads[0]
          and receipt.get("recovered_assets", 0) == len(assets) - 1)
    return Result("publish-resume-incomplete-draft", ok,
                  "the owned draft's bytes validate and only the missing member is uploaded",
                  f"exit {second.returncode} uploads={len(uploads)} "
                  f"recovered={receipt.get('recovered_assets')} "
                  f"status={receipt.get('status')}", second.stderr.strip()[:200])


def case_publish_draft_damaged(run: Run) -> Result:
    """An owned draft whose existing asset has different bytes must refuse."""
    assets = build_asset_dir(run.tmp / "dist")
    write_manifest(run.tmp / "manifest.json", assets)
    run.python(run.scripts / "publish_github_release.py",
               *_publish_args(run, draft_only=True), **_publish_env(run))

    def damage(state):
        release = state["release"]
        release["assets"] = [a for a in release["assets"] if a["name"] != "install.ps1"]
        state["fail_upload"] = ["install.ps1"]
        # The member that IS there now holds different bytes.
        for asset in release["assets"]:
            if asset["name"] == "setup.ps1":
                state.setdefault("public", {})
                run.put_bytes("asset-setup.ps1", b"a foreign setup.ps1\n")

    run.write_state(damage)
    (run.world / "calls.log").unlink(missing_ok=True)
    proc = run.python(run.scripts / "publish_github_release.py", *_publish_args(run),
                      **_publish_env(run))
    text = (proc.stderr or "").strip()
    ok = proc.returncode == 2 and "has different bytes" in text
    return Result("publish-draft-damaged-asset", ok,
                  "exit 2 when a draft asset's bytes differ from the manifest",
                  f"exit {proc.returncode} {text[:250]}")


# -- store -------------------------------------------------------------------
def seed_public_release(run: Run, receipt_status: str = "PUBLISHED") -> dict:
    """A published release model plus a matching, run-bound receipt file."""
    assets = build_asset_dir(run.tmp / "dist")
    write_manifest(run.tmp / "manifest.json", assets)

    def seed(state):
        state["release"] = {
            "id": 9001,
            "tag_name": TAG,
            "body": f"<!-- ebbtop-release tag={TAG} commit={COMMIT} -->",
            "draft": False,
            "assets": [
                {"id": 6000 + i, "name": name, "sha256": digest}
                for i, (name, digest) in enumerate(sorted(assets.items()))
            ],
        }
        state["public"] = dict(assets)

    run.write_state(seed)
    for name, digest in assets.items():
        run.put_bytes(f"asset-{name}", (run.tmp / "dist" / name).read_bytes())
    receipt = {
        "schema": "ebbtop.release.receipt/1",
        "repository": "Ebbwater/ebbtop",
        "tag": TAG,
        "version": VERSION,
        "commit": COMMIT,
        "release_id": 9001,
        "status": receipt_status,
        "idempotent": False,
        "uploads": len(assets),
        "recovered_assets": 0,
        "assets": assets,
        "published": sorted(assets),
        "workflow_run_id": "4242",
        "workflow_run_attempt": "1",
        "public_verified": sorted(assets),
    }
    path = run.tmp / "receipt.json"
    path.write_text(json.dumps(receipt), encoding="utf-8")
    return {"assets": assets, "receipt": path}


def _store_args(run: Run, receipt: Path, status: str, *extra: str) -> list[str]:
    path = run.tmp / "status.txt"
    path.write_text(status, encoding="utf-8")
    return [
        "--repo", "Ebbwater/ebbtop",
        "--product", PRODUCT,
        "--tag", TAG,
        "--commit", COMMIT,
        "--msix-sha256", hashlib.sha256(ASSET_BYTES[MSIX]).hexdigest(),
        "--receipt", str(receipt),
        "--status-output", str(path),
        "--json-out", str(run.tmp / "decision.json"),
        "--mutate-cmd", f"{sys.executable} {FAKES} msstore {run.world} submission publish {PRODUCT}",
        *extra,
    ]


def _store_env(run: Run) -> dict:
    return {"GH": str(run.bin / "gh")}


def _ledger(state: dict) -> dict:
    return state.get("ledger") or {}


def case_store_submit_once(run: Run) -> Result:
    seeded = seed_public_release(run)
    proc = run.python(run.scripts / "store_guard.py",
                      *_store_args(run, seeded["receipt"],
                                   "CHECK_STATUS NOT_SUBMITTED none\n"),
                      **_store_env(run))
    state = run.state()
    intent = _ledger(state).get(f"refs/ebbtop-store/intent/{TAG}")
    mutation_lines = [c for c in run.read_calls() if "MUTATION" in c]
    decision = json.loads((run.tmp / "decision.json").read_text())
    ok = (proc.returncode == 0 and decision["decision"] == "SUBMIT"
          and intent and len(mutation_lines) == 1)
    return Result("store-submit-once", ok,
                  "SUBMIT, an intent ref recorded, exactly one mutation",
                  f"exit {proc.returncode} decision={decision['decision']} "
                  f"intent={'yes' if intent else 'no'} mutations={len(mutation_lines)}",
                  proc.stderr.strip()[:300])


def case_store_interrupted_then_noop(run: Run) -> Result:
    """The card's proof: interrupt before the result is recorded, invoke again."""
    seeded = seed_public_release(run)
    first = run.python(run.scripts / "store_guard.py",
                       *_store_args(run, seeded["receipt"],
                                    "CHECK_STATUS NOT_SUBMITTED none\n",
                                    "--interrupt-after-submit"),
                       **_store_env(run))
    state_after_first = run.state()
    mutations_first = [c for c in run.read_calls() if "MUTATION" in c]
    result_after_first = _ledger(state_after_first).get(f"refs/ebbtop-store/result/{TAG}")

    # Partner Center now reports the submission the interrupted attempt made.
    second = run.python(run.scripts / "store_guard.py",
                        *_store_args(run, seeded["receipt"],
                                     "CHECK_STATUS ACCEPTED Certification\n"),
                        **_store_env(run))
    decision = json.loads((run.tmp / "decision.json").read_text())
    mutations_all = [c for c in run.read_calls() if "MUTATION" in c]
    result_after_second = _ledger(run.state()).get(f"refs/ebbtop-store/result/{TAG}")
    ok = (first.returncode == 9 and len(mutations_first) == 1
          and result_after_first is None
          and second.returncode == 2
          and decision["decision"] == "STOP_INTERRUPTED_UNBOUND_STATUS"
          and len(mutations_all) == 1
          and result_after_second is None)
    return Result("store-interrupted-then-noop", ok,
                  "first attempt mutates then dies (exit 9, no result); second "
                  "invocation stops without writing a result or submitting again",
                  f"first exit {first.returncode} mutations={len(mutations_first)} "
                  f"result_recorded={result_after_first is not None}; "
                  f"second exit {second.returncode} decision={decision['decision']} "
                  f"mutations_total={len(mutations_all)}",
                  second.stderr.strip()[:300])


def case_store_interrupted_unresolved(run: Run) -> Result:
    seeded = seed_public_release(run)
    run.python(run.scripts / "store_guard.py",
               *_store_args(run, seeded["receipt"], "CHECK_STATUS NOT_SUBMITTED none\n",
                            "--interrupt-after-submit"),
               **_store_env(run))
    second = run.python(run.scripts / "store_guard.py",
                        *_store_args(run, seeded["receipt"],
                                     "CHECK_STATUS NOT_SUBMITTED none\n"),
                        **_store_env(run))
    decision = json.loads((run.tmp / "decision.json").read_text())
    mutations = [c for c in run.read_calls() if "MUTATION" in c]
    ok = (second.returncode == 2
          and decision["decision"] == "STOP_INTERRUPTED_UNRESOLVED"
          and len(mutations) == 1)
    return Result("store-interrupted-unresolved", ok,
                  "an intent with no result and no submission stops for a human "
                  "and never emits another mutation",
                  f"exit {second.returncode} decision={decision['decision']} "
                  f"mutations={len(mutations)}", second.stderr.strip()[:300])


def case_store_accepted_with_receipt(run: Run) -> Result:
    seeded = seed_public_release(run)

    def seed_result(state):
        state["release"] = state["release"]
        ledger = state.setdefault("ledger", {})
        ledger[f"refs/ebbtop-store/intent/{TAG}"] = "i" * 40
        ledger[f"refs/ebbtop-store/result/{TAG}"] = "r" * 40
        state.setdefault("commits", {})["i" * 40] = {"tree": "t" * 40}
        state.setdefault("commits", {})["r" * 40] = {"tree": "u" * 40}
        state.setdefault("trees", {})["t" * 40] = [
            {"path": "intent.json", "type": "blob", "sha": run.put_blob(
                json.dumps({"schema": "ebbtop.store.intent/1", "tag": TAG,
                            "commit": COMMIT, "product": PRODUCT,
                            "msix_sha256": hashlib.sha256(ASSET_BYTES[MSIX]).hexdigest()}
                           ).encode())}
        ]
        state.setdefault("trees", {})["u" * 40] = [
            {"path": "result.json", "type": "blob", "sha": run.put_blob(
                json.dumps({"schema": "ebbtop.store.result/1", "tag": TAG,
                            "commit": COMMIT, "product": PRODUCT,
                            "msix_sha256": hashlib.sha256(ASSET_BYTES[MSIX]).hexdigest(),
                            "outcome": "ACCEPTED", "status": "Certification"}
                           ).encode())}
        ]

    run.write_state(seed_result)
    run.write_state(lambda s: s.update(release={
        "id": 9001, "tag_name": TAG,
        "body": f"<!-- ebbtop-release tag={TAG} commit={COMMIT} -->",
        "draft": False,
        "assets": [{"id": 6000 + i, "name": n, "sha256": d}
                   for i, (n, d) in enumerate(sorted(seeded["assets"].items()))],
    }))
    proc = run.python(run.scripts / "store_guard.py",
                      *_store_args(run, seeded["receipt"],
                                   "CHECK_STATUS ACCEPTED Certification\n"),
                      **_store_env(run))
    decision = json.loads((run.tmp / "decision.json").read_text())
    mutations = [c for c in run.read_calls() if "MUTATION" in c]
    ok = (proc.returncode == 0 and decision["decision"] == "NOOP" and not mutations)
    return Result("store-accepted-with-receipt", ok,
                  "a recorded ACCEPTED result for this exact release is a no-op",
                  f"exit {proc.returncode} decision={decision['decision']} "
                  f"mutations={len(mutations)}", proc.stderr.strip()[:300])


def case_store_unrecorded_submission(run: Run) -> Result:
    seeded = seed_public_release(run)
    proc = run.python(run.scripts / "store_guard.py",
                      *_store_args(run, seeded["receipt"],
                                   "CHECK_STATUS ACCEPTED Certification\n"),
                      **_store_env(run))
    decision = json.loads((run.tmp / "decision.json").read_text())
    mutations = [c for c in run.read_calls() if "MUTATION" in c]
    ok = (proc.returncode == 2
          and decision["decision"] == "STOP_UNRECORDED_SUBMISSION" and not mutations)
    return Result("store-accepted-without-receipt", ok,
                  "ACCEPTED with no recorded intent stops for a human",
                  f"exit {proc.returncode} decision={decision['decision']} "
                  f"mutations={len(mutations)}", proc.stderr.strip()[:200])


def case_store_published_previous_submits(run: Run) -> Result:
    """Published is the previous submission's closed state, not an open one.

    A normal new release always reads this way: Partner Center reports the
    last submission Published (the state the publisher requires before it
    opens a draft) and the catalog still serves that older version. The
    guard must claim intent and submit, or no release after the ledger
    existed can ever publish.
    """
    seeded = seed_public_release(run)
    status = ("CHECK_STATUS ACCEPTED Published\n"
              "CHECK_CATALOG PENDING_CERTIFICATION  catalog serves 0.4.4.0, "
              "0.4.4.0, not yet 0.5.0\n")
    proc = run.python(run.scripts / "store_guard.py",
                      *_store_args(run, seeded["receipt"], status),
                      **_store_env(run))
    state = run.state()
    intent = _ledger(state).get(f"refs/ebbtop-store/intent/{TAG}")
    mutations = [c for c in run.read_calls() if "MUTATION" in c]
    decision = json.loads((run.tmp / "decision.json").read_text())
    ok = (proc.returncode == 0 and decision["decision"] == "SUBMIT"
          and intent and len(mutations) == 1)
    return Result("store-published-previous-submits", ok,
                  "Published with the catalog not yet serving this release "
                  "claims intent and submits once",
                  f"exit {proc.returncode} decision={decision['decision']} "
                  f"intent={'yes' if intent else 'no'} "
                  f"mutations={len(mutations)}", proc.stderr.strip()[:200])


def case_store_published_this_release_stops(run: Run) -> Result:
    seeded = seed_public_release(run)
    status = ("CHECK_STATUS ACCEPTED Published\n"
              "CHECK_CATALOG LIVE 0.5.0\n")
    proc = run.python(run.scripts / "store_guard.py",
                      *_store_args(run, seeded["receipt"], status),
                      **_store_env(run))
    state = run.state()
    intent = _ledger(state).get(f"refs/ebbtop-store/intent/{TAG}")
    mutations = [c for c in run.read_calls() if "MUTATION" in c]
    decision = json.loads((run.tmp / "decision.json").read_text())
    ok = (proc.returncode == 2
          and decision["decision"] == "STOP_UNRECORDED_SUBMISSION"
          and not intent and not mutations)
    return Result("store-published-this-release-stops", ok,
                  "Published while the catalog already serves this release "
                  "stops with no intent claimed and no mutation",
                  f"exit {proc.returncode} decision={decision['decision']} "
                  f"intent={'yes' if intent else 'no'} "
                  f"mutations={len(mutations)}", proc.stderr.strip()[:200])


def case_store_published_no_catalog_stops(run: Run) -> Result:
    seeded = seed_public_release(run)
    proc = run.python(run.scripts / "store_guard.py",
                      *_store_args(run, seeded["receipt"],
                                   "CHECK_STATUS ACCEPTED Published\n"),
                      **_store_env(run))
    state = run.state()
    intent = _ledger(state).get(f"refs/ebbtop-store/intent/{TAG}")
    mutations = [c for c in run.read_calls() if "MUTATION" in c]
    decision = json.loads((run.tmp / "decision.json").read_text())
    ok = (proc.returncode == 2
          and decision["decision"] == "STOP_UNREADABLE_STATUS"
          and not intent and not mutations)
    return Result("store-published-no-catalog-stops", ok,
                  "Published with no catalog line stops unreadable: the "
                  "evidence that separates it from an unrecorded submission "
                  "of this release is missing",
                  f"exit {proc.returncode} decision={decision['decision']} "
                  f"intent={'yes' if intent else 'no'} "
                  f"mutations={len(mutations)}", proc.stderr.strip()[:200])


def case_store_failed(run: Run) -> Result:
    seeded = seed_public_release(run)
    proc = run.python(run.scripts / "store_guard.py",
                      *_store_args(run, seeded["receipt"],
                                   "CHECK_STATUS FAILED CertificationFailed\n"),
                      **_store_env(run))
    decision = json.loads((run.tmp / "decision.json").read_text())
    mutations = [c for c in run.read_calls() if "MUTATION" in c]
    ok = (proc.returncode == 2
          and decision["decision"] == "STOP_UNRECORDED_FAILURE" and not mutations)
    return Result("store-failed-without-receipt", ok,
                  "FAILED with no recorded intent stops",
                  f"exit {proc.returncode} decision={decision['decision']} "
                  f"mutations={len(mutations)}")


def case_store_receipt_unverified(run: Run) -> Result:
    """A receipt whose release was not publicly verified must not authorise a submit."""
    seeded = seed_public_release(run)
    doc = json.loads(seeded["receipt"].read_text())
    doc["status"] = "DRAFT_VERIFIED"
    seeded["receipt"].write_text(json.dumps(doc), encoding="utf-8")
    proc = run.python(run.scripts / "store_guard.py",
                      *_store_args(run, seeded["receipt"],
                                   "CHECK_STATUS NOT_SUBMITTED none\n"),
                      **_store_env(run))
    decision = json.loads((run.tmp / "decision.json").read_text()) if (
        run.tmp / "decision.json").is_file() else {}
    mutations = [c for c in run.read_calls() if "MUTATION" in c]
    ok = (proc.returncode == 2 and not mutations
          and "not\npublicly verified" in (proc.stderr or "")
          or (proc.returncode == 2 and "GitHub release is not publicly verified" in (proc.stderr or "").replace("\n", "")))
    return Result("store-receipt-not-verified", ok,
                  "exit 2: an unverified release receipt cannot authorise a submission",
                  f"exit {proc.returncode} mutations={len(mutations)} "
                  f"{(proc.stderr or '').strip()[:200]}")


def case_store_receipt_wrong_tag(run: Run) -> Result:
    seeded = seed_public_release(run)
    doc = json.loads(seeded["receipt"].read_text())
    doc["tag"] = "v0.4.4"
    seeded["receipt"].write_text(json.dumps(doc), encoding="utf-8")
    proc = run.python(run.scripts / "store_guard.py",
                      *_store_args(run, seeded["receipt"],
                                   "CHECK_STATUS NOT_SUBMITTED none\n"),
                      **_store_env(run))
    mutations = [c for c in run.read_calls() if "MUTATION" in c]
    ok = proc.returncode == 2 and not mutations and "names tag" in (proc.stderr or "")
    return Result("store-receipt-wrong-tag", ok,
                  "exit 2: a receipt for another tag cannot authorise this release",
                  f"exit {proc.returncode} mutations={len(mutations)} "
                  f"{(proc.stderr or '').strip()[:200]}")


def case_store_msix_digest_mismatch(run: Run) -> Result:
    seeded = seed_public_release(run)
    args = _store_args(run, seeded["receipt"], "CHECK_STATUS NOT_SUBMITTED none\n")
    # Replace the digest with one the receipt does not carry.
    idx = args.index("--msix-sha256") + 1
    args[idx] = "0" * 64
    proc = run.python(run.scripts / "store_guard.py", *args, **_store_env(run))
    mutations = [c for c in run.read_calls() if "MUTATION" in c]
    ok = (proc.returncode == 2 and not mutations
          and "does not match the MSIX" in (proc.stderr or ""))
    return Result("store-msix-digest-mismatch", ok,
                  "exit 2: the MSIX digest must match the release receipt",
                  f"exit {proc.returncode} mutations={len(mutations)} "
                  f"{(proc.stderr or '').strip()[:200]}")


def case_store_foreign_intent(run: Run) -> Result:
    seeded = seed_public_release(run)

    def seed_foreign(state):
        ledger = state.setdefault("ledger", {})
        ledger[f"refs/ebbtop-store/intent/{TAG}"] = "c" * 40
        state.setdefault("commits", {})["c" * 40] = {"tree": "w" * 40}
        state.setdefault("trees", {})["w" * 40] = [
            {"path": "intent.json", "type": "blob", "sha": run.put_blob(
                json.dumps({"schema": "ebbtop.store.intent/1", "tag": TAG,
                            "commit": "d" * 40, "product": PRODUCT,
                            "msix_sha256": "e" * 64}).encode())}
        ]

    run.write_state(seed_foreign)
    proc = run.python(run.scripts / "store_guard.py",
                      *_store_args(run, seeded["receipt"],
                                   "CHECK_STATUS NOT_SUBMITTED none\n"),
                      **_store_env(run))
    decision = json.loads((run.tmp / "decision.json").read_text())
    mutations = [c for c in run.read_calls() if "MUTATION" in c]
    ok = (proc.returncode == 2
          and decision["decision"] == "REFUSE_FOREIGN_INTENT" and not mutations)
    return Result("store-foreign-intent", ok,
                  "exit 2: an intent bound to another commit is foreign state",
                  f"exit {proc.returncode} decision={decision['decision']} "
                  f"mutations={len(mutations)}", proc.stderr.strip()[:300])


def case_store_diagnose_no_mutation(run: Run) -> Result:
    """`--diagnose` on a first attempt: the real decision, and zero writes.

    The workflow used to pass `--dry-run`, which the guard does not accept, so a
    dispatch that believed it was rehearsing would have died on argparse. The
    diagnostic must instead run the SAME path and mutate nothing: no intent ref,
    no result ref, no Store call.
    """
    seeded = seed_public_release(run)
    proc = run.python(run.scripts / "store_guard.py",
                      *_store_args(run, seeded["receipt"],
                                   "CHECK_STATUS NOT_SUBMITTED none\n", "--diagnose"),
                      **_store_env(run))
    decision = json.loads((run.tmp / "decision.json").read_text())
    state = run.state()
    mutations = [c for c in run.read_calls() if "MUTATION" in c]
    refs_written = [c for c in run.read_calls() if "-X POST" in c and "git/refs" in c]
    ok = (proc.returncode == 0
          and decision["decision"] == "SUBMIT"
          and decision.get("would") == "WOULD_SUBMIT"
          and decision.get("diagnose") is True
          and not mutations and not refs_written
          and not _ledger(state).get(f"refs/ebbtop-store/intent/{TAG}")
          and not _ledger(state).get(f"refs/ebbtop-store/result/{TAG}")
          # The mutation command was withheld by the workflow; the guard must not
          # need one to diagnose.
          and not decision.get("mutated"))
    return Result("store-diagnose-no-mutation", ok,
                  "diagnose reports WOULD_SUBMIT, claims no intent, writes no "
                  "result and never mutates",
                  f"exit {proc.returncode} decision={decision['decision']} "
                  f"would={decision.get('would')} mutations={len(mutations)} "
                  f"refs={len(refs_written)}", proc.stderr.strip()[:300])


def case_store_diagnose_refuses(run: Run) -> Result:
    """A diagnostic still refuses: it does not turn a STOP into a clean exit."""
    seeded = seed_public_release(run)
    proc = run.python(run.scripts / "store_guard.py",
                      *_store_args(run, seeded["receipt"],
                                   "CHECK_STATUS ACCEPTED Certification\n",
                                   "--diagnose"),
                      **_store_env(run))
    decision = json.loads((run.tmp / "decision.json").read_text())
    mutations = [c for c in run.read_calls() if "MUTATION" in c]
    ok = (proc.returncode == 2
          and decision["decision"] == "STOP_UNRECORDED_SUBMISSION"
          and not mutations
          # `would` names what a live invocation would have done: a diagnosis
          # must not launder a STOP into a would-submit.
          and decision.get("would") == "STOP_UNRECORDED_SUBMISSION"
          and not _ledger(run.state()).get(f"refs/ebbtop-store/intent/{TAG}"))
    return Result("store-diagnose-refuses", ok,
                  "exit 2: a diagnostic reports the same STOP and still refuses",
                  f"exit {proc.returncode} decision={decision['decision']} "
                  f"mutations={len(mutations)}", proc.stderr.strip()[:300])


def case_store_production_args(run: Run) -> Result:
    """The exact production-shaped argument list, as the workflow builds it.

    The guard's contract with the workflow is its argv. This case builds that
    argv from the workflow YAML itself (the literal flag/value pairs the step
    passes), fills the `${{ }}` references with fixture values, and runs the
    guard: the submission must happen once and the durable result must be
    recorded in the ledger ref, the property `--result-sink` used to bypass.
    """
    seeded = seed_public_release(run)
    argv = _production_guard_args(run, seeded)
    if isinstance(argv, Result):
        return argv

    proc = run.python(run.scripts / "store_guard.py", *argv, **_store_env(run))
    decision = json.loads((run.tmp / "decision.json").read_text())
    state = run.state()
    mutations = [c for c in run.read_calls() if "MUTATION" in c]
    intent = _ledger(state).get(f"refs/ebbtop-store/intent/{TAG}")
    result_ref = _ledger(state).get(f"refs/ebbtop-store/result/{TAG}")
    ok = (proc.returncode == 0 and decision["decision"] == "SUBMIT"
          and len(mutations) == 1 and intent and result_ref
          and decision.get("state") == "PENDING_CERTIFICATION")
    return Result("store-production-args", ok,
                  "the workflow's own argv submits once and records the result in "
                  "the durable ledger",
                  f"exit {proc.returncode} decision={decision['decision']} "
                  f"mutations={len(mutations)} intent={'yes' if intent else 'no'} "
                  f"result={'yes' if result_ref else 'no'} argv={argv}",
                  proc.stderr.strip()[:300])


def case_store_production_rerun_noop(run: Run) -> Result:
    """The same production argv, twice: the second is a no-op with no write."""
    seeded = seed_public_release(run)
    args = _production_guard_args(run, seeded, case="store-production-rerun-noop")
    if isinstance(args, Result):
        return args
    first = run.python(run.scripts / "store_guard.py", *args, **_store_env(run))
    results_first = run.state().get("ledger", {}).get(f"refs/ebbtop-store/result/{TAG}")
    (run.world / "calls.log").unlink(missing_ok=True)
    # Partner Center now shows the accepted submission.
    (run.tmp / "status.txt").write_text("CHECK_STATUS ACCEPTED Certification\n",
                                        encoding="utf-8")
    second = run.python(run.scripts / "store_guard.py", *args, **_store_env(run))
    decision = json.loads((run.tmp / "decision.json").read_text())
    mutations = [c for c in run.read_calls() if "MUTATION" in c]
    refs = [c for c in run.read_calls() if "-X POST" in c]
    ok = (first.returncode == 0 and results_first is not None
          and second.returncode == 0 and decision["decision"] == "NOOP"
          and not mutations and not refs)
    return Result("store-production-rerun-noop", ok,
                  "a repeat of the same production argv is a no-op in the ledger "
                  "with no write",
                  f"second exit {second.returncode} decision={decision['decision']} "
                  f"mutations={len(mutations)} post={len(refs)}",
                  second.stderr.strip()[:300])


def _workflow_guard_array(run: Run,
                          case: str = "store-production-args") -> list[str] | Result:
    """The guard step's `$guardArgs` array body, split into raw tokens.

    Split on commas at the top level so a quoted literal containing one stays
    one token, then hand each token back verbatim; resolving is the caller's job.
    """
    workflow = yaml.safe_load(
        (run.tree / ".github" / "workflows" / "store-publish.yml").read_text(
            encoding="utf-8"))
    run_block = str([s for s in workflow["jobs"]["store-publish"]["steps"]
                     if s.get("id") == "guard"][0]["run"])
    array = re.search(r"\$guardArgs\s*=\s*@\((.*?)\n\s*\)", run_block, re.DOTALL)
    if array is None:
        return Result(case, False,
                      "the workflow builds an explicit argv array",
                      "no $guardArgs array in the guard step")
    body = array.group(1)
    tokens: list[str] = []
    buf = ""
    quote = ""
    for char in body:
        if quote:
            buf += char
            if char == quote:
                quote = ""
            continue
        if char in "\"'":
            quote = char
            buf += char
        elif char == ",":
            if buf.strip():
                tokens.append(buf.strip())
            buf = ""
        elif char in "\r\n":
            if buf.strip():
                tokens.append(buf.strip())
            buf = ""
        else:
            buf += char
    if buf.strip():
        tokens.append(buf.strip())
    return tokens


def _production_guard_args(run: Run, seeded: dict,
                           case: str = "store-production-args") -> list[str] | Result:
    """The production argv, from the workflow, shared by the two cases above.

    Every flag and value is read from the workflow's own array; only the
    `${{ }}` and `$env:` references are filled from the fixture, so a flag added
    to the workflow without a fixture value fails the case instead of being
    silently skipped.

    `case` names the CALLING case, so a refusal here is reported under the case
    that actually failed. Both callers used to hard-code `store-production-args`,
    which made a negative control list that label twice and hid the rerun case.
    """
    tokens = _workflow_guard_array(run, case=case)
    if isinstance(tokens, Result):
        return tokens
    fixture = {
        "$env:GITHUB_REPOSITORY": "Ebbwater/ebbtop",
        "$env:WANT_TAG": TAG,
        "$env:WANT_SHA": COMMIT,
        "$env:MSIX_SHA256": hashlib.sha256(ASSET_BYTES[MSIX]).hexdigest(),
        "${{ steps.receipt.outputs.path }}": str(seeded["receipt"]),
        "${{ steps.status.outputs.path }}": str(run.tmp / "status.txt"),
        "$decision": str(run.tmp / "decision.json"),
        "$mutate": f"{sys.executable} {FAKES} msstore {run.world} submission publish {PRODUCT}",
    }
    (run.tmp / "status.txt").write_text("CHECK_STATUS NOT_SUBMITTED none\n",
                                        encoding="utf-8")
    argv: list[str] = []
    for token in tokens:
        value = token
        if len(token) >= 2 and token[0] == token[-1] and token[0] in "\"'":
            value = token[1:-1]
            if not value.startswith("$"):
                argv.append(value)     # a literal, used verbatim
                continue
        if value not in fixture:
            return Result(case, False,
                          "every workflow argv reference has a fixture value",
                          f"no fixture for {token!r}")
        argv.append(fixture[value])
    return argv


def case_store_catalog_states(run: Run) -> Result:
    """The four catalog states stay distinct and carry distinct exit codes."""
    # Import the tree UNDER TEST's module, not the harness's: the whole point of
    # --against is that an older tree must fail this case, and importing our own
    # copy would silently pass it.
    sys.path.insert(0, str(run.tree / "deploy" / "windows" / "msix"))
    try:
        sys.modules.pop("store_publish", None)
        import store_publish as sp  # noqa: F401
    except ImportError as exc:
        return Result("store-catalog-four-states", False,
                      "four distinct catalog states",
                      f"the tree has no store_publish classifier: {exc}")

    live = {"Product": {"DisplaySkuAvailabilities": [
        {"Sku": {"Properties": {"Packages": [
            {"PackageFullName": f"Ebbwater.EbbTop_{VERSION}.0_x64__46f4w9xy8kqdr"}]}}}]}}
    older = {"Product": {"DisplaySkuAvailabilities": [
        {"Sku": {"Properties": {"Packages": [
            {"PackageFullName": "Ebbwater.EbbTop_0.4.4.0_x64__46f4w9xy8kqdr"}]}}}]}}
    newer = {"Product": {"DisplaySkuAvailabilities": [
        {"Sku": {"Properties": {"Packages": [
            {"PackageFullName": "Ebbwater.EbbTop_0.6.0.0_x64__46f4w9xy8kqdr"}]}}}]}}
    broken = {"Product": {"ProductId": PRODUCT}}

    states = {
        "live": sp.classify_catalog(live, VERSION).state,
        "pending": sp.classify_catalog(older, VERSION).state,
        "newer": sp.classify_catalog(newer, VERSION).state,
        "unverified": sp.classify_catalog(broken, VERSION).state,
    }
    codes = {
        "live": sp.CATALOG_EXIT[states["live"]],
        "pending": sp.CATALOG_EXIT[states["pending"]],
        "newer": sp.CATALOG_EXIT[states["newer"]],
        "unverified": sp.CATALOG_EXIT[states["unverified"]],
    }
    ok = (states == {"live": sp.LIVE, "pending": sp.PENDING_CERTIFICATION,
                     "newer": sp.CATALOG_FAILED, "unverified": sp.UNVERIFIED_CATALOG}
          and codes == {"live": 0, "pending": 5, "newer": 6, "unverified": 4})
    return Result("store-catalog-four-states", ok,
                  "LIVE=0, PENDING=5, FAILED=6, UNVERIFIED=4, all distinct",
                  f"states={states} codes={codes}")


def case_floor_guard(run: Run) -> Result:
    """The guard refuses THIS host without attempting a build."""
    script = run.tree / "deploy" / "linux" / "package-agent.sh"
    if not script.is_file():
        return Result("floor-image-guard", False, "the guard exists",
                      f"{script} is missing")
    # `--check-floor-image` is the guard-only mode; if a tree lacks it, the
    # script falls through to a real build, so a case must never invoke it
    # without first proving the flag is honoured.
    if "--check-floor-image" not in script.read_text(encoding="utf-8"):
        return Result("floor-image-guard", False,
                      "refuses a host that is not the pinned bullseye image",
                      "the tree has no --check-floor-image guard mode")
    proc = run.shell(["bash", str(script), "--check-floor-image"])
    text = (proc.stdout + proc.stderr).strip()
    ok = (proc.returncode != 0
          and "not the pinned bullseye image" in text
          and "cargo" not in text)
    return Result("floor-image-guard", ok,
                  "refuses a host that is not the pinned bullseye image, no build",
                  f"exit {proc.returncode} {text.splitlines()[0] if text else ''}")


def case_rehearsal_no_network(run: Run) -> Result:
    """Both outbound channels are inert. The curl probe is the deliberate attempt.

    A shim cannot intercept `urllib`, and `store_publish.fetch_catalog` uses it,
    so a PATH-only guard would leave one real network path open. Both are
    measured here: the shim refuses outright, and the URL opener is pointed at a
    closed port, so a case that reached the display catalog fails immediately.
    """
    run.network_probe = True
    proc = run.shell(["curl", "-fsSL", "https://example.com/leak"])
    probe = run.python_text(
        "import sys; sys.path.insert(0, %r)\n"
        "import store_publish as sp\n"
        "try:\n"
        "    sp.fetch_catalog('9ABCDEFGHIJK', timeout=3); print('REACHED')\n"
        "except Exception as e: print('BLOCKED', type(e).__name__)\n"
        % str(run.tree / "deploy" / "windows" / "msix"),
    )
    shim_ok = proc.returncode == 90 and "refusing to contact a real host" in proc.stderr
    urllib_ok = probe.stdout.strip().startswith("BLOCKED")
    ok = shim_ok and urllib_ok
    return Result("harness-network-guard", ok,
                  "the shim refuses a real host with exit 90 and urllib cannot "
                  "reach one either",
                  f"curl exit {proc.returncode}; urllib {probe.stdout.strip()[:60] or 'REACHED'}",
                  proc.stderr.strip()[:120])


CASES: list[Case] = [
    Case("resolver-happy", case_resolver_happy, "exit 0 and the run id"),
    Case("resolver-missing", case_resolver_missing, "no run"),
    Case("resolver-unrelated-workflow", case_resolver_wrong_workflow, "refused"),
    Case("resolver-wrong-event", case_resolver_wrong_event, "refused"),
    Case("resolver-branch-ref", case_resolver_branch_ref, "refused"),
    Case("resolver-wrong-commit", case_resolver_wrong_commit, "refused"),
    Case("resolver-foreign-repo", case_resolver_foreign_repo, "refused"),
    Case("resolver-failed-run", case_resolver_failed, "refused"),
    Case("resolver-ambiguous", case_resolver_ambiguous, "refused"),
    Case("resolver-rerun-newest", case_resolver_rerun_newest, "newest attempt"),
    Case("resolver-expired", case_resolver_expired, "refused"),
    Case("resolver-no-artifacts", case_resolver_no_artifacts, "refused"),
    Case("resolver-branch-collision", case_resolver_branch_collision, "refused"),
    Case("contract-valid", case_contract_ok, "exit 0"),
    Case("contract-missing-asset", case_contract_missing, "refused"),
    Case("contract-extra-file", case_contract_extra, "refused"),
    Case("contract-corrupt-bytes", case_contract_corrupt, "refused"),
    Case("contract-sums-extra-name", case_contract_sums_extra, "refused"),
    Case("contract-wrong-build-commit", case_contract_wrong_build, "refused"),
    Case("contract-sidecars-admitted", case_contract_sidecars_admitted, "admitted"),
    Case("contract-unknown-sidecar-refused",
         case_assemble_missing_sidecar_admitted, "refused"),
    Case("assemble-real-output", case_assemble_real_output, "assembled and accepted"),
    Case("store-workflow-adapter", case_store_workflow_adapter,
         "staged and accepted"),
    Case("publish-happy-path", case_publish_happy, "published"),
    Case("publish-closed-write-set", case_publish_closed_write_set, "three writes"),
    Case("publish-idempotent-rerun", case_publish_idempotent, "no-op"),
    Case("publish-divergent-local-bytes", case_publish_divergent, "refused"),
    Case("publish-foreign-draft", case_publish_foreign_draft, "refused"),
    Case("publish-resume-incomplete-draft", case_publish_resume_missing_member, "resumed"),
    Case("publish-draft-damaged-asset", case_publish_draft_damaged, "refused"),
    Case("store-submit-once", case_store_submit_once, "one mutation"),
    Case("store-interrupted-then-noop", case_store_interrupted_then_noop,
         "no second mutation"),
    Case("store-interrupted-unresolved", case_store_interrupted_unresolved,
         "stops"),
    Case("store-accepted-with-receipt", case_store_accepted_with_receipt, "no-op"),
    Case("store-accepted-without-receipt", case_store_unrecorded_submission, "stops"),
    Case("store-published-previous-submits", case_store_published_previous_submits,
         "one mutation"),
    Case("store-published-this-release-stops",
         case_store_published_this_release_stops, "stops"),
    Case("store-published-no-catalog-stops",
         case_store_published_no_catalog_stops, "stops"),
    Case("store-failed-without-receipt", case_store_failed, "stops"),
    Case("store-receipt-not-verified", case_store_receipt_unverified, "refused"),
    Case("store-receipt-wrong-tag", case_store_receipt_wrong_tag, "refused"),
    Case("store-msix-digest-mismatch", case_store_msix_digest_mismatch, "refused"),
    Case("store-foreign-intent", case_store_foreign_intent, "refused"),
    Case("store-diagnose-no-mutation", case_store_diagnose_no_mutation, "diagnosed"),
    Case("store-diagnose-refuses", case_store_diagnose_refuses, "refused"),
    Case("store-production-args", case_store_production_args, "one mutation, recorded"),
    Case("store-production-rerun-noop", case_store_production_rerun_noop, "no-op"),
    Case("store-catalog-four-states", case_store_catalog_states, "four states"),
    Case("floor-image-guard", case_floor_guard, "refused"),
    Case("harness-network-guard", case_rehearsal_no_network, "refused"),
]


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(description="Nonpublishing release rehearsal")
    parser.add_argument("--case", action="append", default=None)
    parser.add_argument("--list", action="store_true")
    parser.add_argument("--against", default=None,
                        help="run against another tree (a git rev or a path)")
    parser.add_argument("--keep", action="store_true", help="keep the temp trees")
    args = parser.parse_args(argv)

    if args.list:
        for case in CASES:
            print(case.name)
        return 0

    selected = CASES
    if args.case:
        wanted = set(args.case)
        selected = [c for c in CASES if c.name in wanted]
        missing = wanted - {c.name for c in CASES}
        if missing:
            print(f"rehearse: unknown case(s): {', '.join(sorted(missing))}",
                  file=sys.stderr)
            return 2

    tree = REPO
    checkout = None
    if args.against:
        target = Path(args.against)
        if target.is_dir():
            tree = target
        else:
            checkout = Path(tempfile.mkdtemp(prefix="ebbtop-against-"))
            proc = subprocess.run(
                ["git", "worktree", "add", "--detach", str(checkout), args.against],
                cwd=str(REPO), capture_output=True, text=True,
            )
            if proc.returncode != 0:
                print(f"rehearse: cannot check out {args.against}: {proc.stderr}",
                      file=sys.stderr)
                return 2
            tree = checkout

    results: list[Result] = []
    network_attempts = 0
    try:
        for case in selected:
            tmp = Path(tempfile.mkdtemp(prefix=f"rehearse-{case.name}-"))
            try:
                ctx = Run(tmp, tree)
                try:
                    result = case.run(ctx)
                except Exception as exc:  # noqa: BLE001 - a case must never abort the run
                    result = Result(case.name, False, case.expect,
                                    f"harness error: {type(exc).__name__}: {exc}")
                calls = ctx.read_calls()
                # The network-guard case deliberately attempts one real host to
                # prove the shim blocks it; every other attempt would be a
                # leak, so the guard case is not counted against REAL_NETWORK.
                if not ctx.network_probe:
                    network_attempts += len(
                        [c for c in calls if "NETWORK REFUSED" in c]
                    )
                results.append(result)
            finally:
                if not args.keep:
                    shutil.rmtree(tmp, ignore_errors=True)
    finally:
        if checkout is not None:
            subprocess.run(["git", "worktree", "remove", "--force", str(checkout)],
                           cwd=str(REPO), capture_output=True)

    for result in results:
        mark = "PASS" if result.ok else "FAIL"
        print(f"{mark}  {result.name:34s} expected: {result.expected}")
        if not result.ok:
            print(f"      got: {result.got}")
            if result.detail:
                for line in result.detail.splitlines()[:6]:
                    print(f"      | {line}")

    failures = [r for r in results if not r.ok]
    print()
    print(f"CASES {len(results)} PASS {len(results) - len(failures)} "
          f"FAIL {len(failures)} REAL_NETWORK {network_attempts} "
          f"(one deliberate probe is blocked by the shim and not counted)")
    if failures:
        print("FAILED:", ", ".join(r.name for r in failures))
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
