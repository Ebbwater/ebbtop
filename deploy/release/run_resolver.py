#!/usr/bin/env python3
"""Resolve the hosted build runs a release tag owns, and refuse anything else.

A release is one owner action: pushing `vX.Y.Z`. The platform builds
(`windows-build`, `macos-agent`, `macos-gui`) start from that push, and the
release workflow has to find *those* runs and no others. `assemble.sh` already
refuses a run whose head commit or conclusion is wrong, but it takes the run id
from a human, and every mistake before the run id exists is silent: a run from a
branch push, a run of another workflow, a run for another repository, a run of
the same commit whose artifacts GitHub has since expired, or two contradictory
attempts for the same commit.

This resolver answers exactly one question, bounded in time:

    which run, if any, IS the hosted build of <workflow> for <tag>@<commit>?

The binding predicate is deliberately narrow, repository, workflow file, event
`push`, ref `refs/tags/<tag>`, head commit, because each of those fields is a
way a "matching" run can be the wrong run. A branch that shares the tag's name
makes the run's `head_branch` ambiguous, so that is refused too.

Rerun decision table, stated once and implemented below:

    no candidate run                     -> REFUSED  (nothing to resolve)
    candidates, none match every binding -> REFUSED, listing each mismatch
    any matching run still running       -> REFUSED  (waitable; caller polls)
    newest attempt succeeded             -> CHOSEN   (newest wins)
    newest attempt failed, older succeeded-> REFUSED  (ambiguous: which bytes?)
    newest attempt failed                -> REFUSED  (a failed build is not assembled)

"Newest wins" is safe because every attempt of one tag push builds one commit,
and `assemble.sh` re-proves the BUILD stamp of whatever bytes it downloads. The
ambiguous row is the one that must never be guessed: shipping the older green
bytes after a newer red attempt is exactly the silent divergence this refuses.

Usage:
  run_resolver.py --repo R --workflow .github/workflows/windows-build.yml
                  --tag v0.5.0 --commit <sha> [--event push]
                  [--timeout 1200] [--interval 15] [--json] [--gh gh]

Exit codes: 0 resolved (prints the run id), 2 refused with a reason on stderr.
"""

from __future__ import annotations

import argparse
import json
import os
import re
import subprocess
import sys
import time

TAG_RE = re.compile(r"^v\d+\.\d+\.\d+$")
REPO_RE = re.compile(r"^[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+$")
SHA_RE = re.compile(r"^[0-9a-f]{40}$")

REFUSED = 2

# Every refusal reason is a stable token so a rehearsal can assert the reason
# instead of only the exit code. Keep these strings unique.
R_NO_RUNS = "no run for this workflow at this commit"
R_NO_MATCH = "no run matches the tag's bindings"
R_REF_CONFLICT = "a branch shares the tag's name"
R_IN_PROGRESS = "run is still in progress"
R_AMBIGUOUS = "ambiguous: a newer attempt failed after an older success"
R_FAILED = "run did not succeed"
R_EXPIRED = "run artifacts have expired"
R_NO_ARTIFACTS = "run published no artifacts"
R_UNREADABLE = "runs API read failed"
R_GH = "gh is not runnable"
R_API_SHAPE = "unreadable runs API response"


class Refusal(Exception):
    """The runs on offer are not the release's runs; say why and stop."""

    def __init__(self, reason: str, detail: str = "") -> None:
        super().__init__(reason)
        self.reason = reason
        self.detail = detail


class RunSource:
    """Reads the runs API through `gh`, so fixtures can substitute it."""

    def __init__(self, gh: str = "gh", env: dict | None = None) -> None:
        self.gh = gh
        self.env = env

    def runs_for_sha(self, repo: str, sha: str, workflow_file: str) -> list[dict]:
        payload = self._get(f"repos/{repo}/actions/runs?head_sha={sha}&per_page=100")
        runs = payload.get("workflow_runs")
        if runs is None:
            raise Refusal(R_API_SHAPE, "no workflow_runs key")
        # The workflow filter is applied here rather than in the query so one
        # fixture payload can carry runs of several workflows, which is what the
        # unrelated-workflow case needs.
        return [r for r in runs if _workflow_matches(r, workflow_file)]

    def artifacts_for_run(self, repo: str, run_id: int) -> list[dict]:
        payload = self._get(f"repos/{repo}/actions/runs/{run_id}/artifacts")
        return payload.get("artifacts") or []

    def branch_shares_tag_name(self, repo: str, tag: str) -> bool:
        """True when a branch ref of the same name exists (ref ambiguity)."""
        payload = self._get(f"repos/{repo}/git/matching-refs/heads/{tag}")
        return bool(payload) if isinstance(payload, list) else False

    def _get(self, path: str):
        argv = [self.gh, "api", path]
        try:
            proc = subprocess.run(
                argv, check=False, capture_output=True, text=True, env=self.env
            )
        except OSError as e:
            raise Refusal(R_GH, str(e)) from e
        if proc.returncode != 0:
            text = (proc.stderr or proc.stdout or "").strip()
            last = text.splitlines()[-1] if text else "no output"
            raise Refusal(R_UNREADABLE, f"{path}: {last}")
        try:
            return json.loads(proc.stdout)
        except json.JSONDecodeError as e:
            raise Refusal(R_API_SHAPE, f"{path}: {e}") from e


def _workflow_matches(run: dict, workflow_file: str) -> bool:
    if not workflow_file:
        return True
    path = str(run.get("path") or "")
    leaf = workflow_file.split("/")[-1]
    return path == workflow_file or path.endswith("/" + leaf)


def ref_of(run: dict) -> str:
    """The ref the run built, as `refs/<kind>/<name>`.

    A tag push and a branch push carry the same `event` and only differ in the
    name, so a tag-shaped `head_branch` on a push run is read as a tag; the
    branch/tag collision is caught separately by `branch_shares_tag_name`.
    """
    event = str(run.get("event") or "")
    branch = str(run.get("head_branch") or "")
    if not branch:
        return ""
    if event == "push" and TAG_RE.fullmatch(branch):
        return f"refs/tags/{branch}"
    if event in ("pull_request", "pull_request_target"):
        return f"refs/pull/{branch}"
    return f"refs/heads/{branch}"


def binding_defects(run: dict, repo: str, tag: str, commit: str, event: str) -> list[str]:
    """Every way this run is not the tag's run, as human-readable sentences."""
    rid = run.get("id")
    where = f"run {rid}"
    defects: list[str] = []
    for field, label in (("head_repository", "built code from"),
                         ("repository", "belongs to")):
        full = str((run.get(field) or {}).get("full_name") or "")
        if full and full != repo:
            defects.append(f"{where} {label} {full}")
    if str(run.get("event") or "") != event:
        defects.append(f"{where} is a '{run.get('event')}' run, not a '{event}' run")
    ref = ref_of(run)
    if ref != f"refs/tags/{tag}":
        defects.append(f"{where} was built from {ref or 'an unknown ref'}, not refs/tags/{tag}")
    sha = str(run.get("head_sha") or "")
    if sha != commit:
        defects.append(f"{where} was built from {sha[:12] or 'nothing'}, not {commit[:12]}")
    return defects


def _recency(run: dict) -> tuple[int, int]:
    return (int(run.get("run_number") or 0), int(run.get("id") or 0))


def bind(runs: list[dict], repo: str, tag: str, commit: str, event: str = "push") -> dict:
    """Choose the one run the tag owns, or raise Refusal naming the defect."""
    if not REPO_RE.fullmatch(repo):
        raise Refusal(R_NO_MATCH, f"repository is not OWNER/REPO: {repo!r}")
    if not TAG_RE.fullmatch(tag):
        raise Refusal(R_NO_MATCH, f"tag is not vX.Y.Z: {tag!r}")
    if not SHA_RE.fullmatch(commit):
        raise Refusal(R_NO_MATCH, f"commit is not a full 40-character sha: {commit!r}")

    if not runs:
        raise Refusal(R_NO_RUNS, f"nothing to resolve for {commit[:12]}")

    defects: list[str] = []
    bound: list[dict] = []
    for run in runs:
        found = binding_defects(run, repo, tag, commit, event)
        if found:
            defects.extend(found)
        else:
            bound.append(run)

    if not bound:
        raise Refusal(R_NO_MATCH, "; ".join(defects[:4]) or "no candidate run")

    unfinished = [r for r in bound if str(r.get("status") or "") != "completed"]
    if unfinished:
        newest = max(unfinished, key=_recency)
        raise Refusal(
            R_IN_PROGRESS,
            f"run {newest.get('id')} status {newest.get('status')}",
        )

    newest = max(bound, key=_recency)
    conclusion = str(newest.get("conclusion") or "")
    if conclusion == "success":
        return newest

    older_green = [
        r for r in bound
        if _recency(r) < _recency(newest) and str(r.get("conclusion") or "") == "success"
    ]
    if older_green:
        raise Refusal(
            R_AMBIGUOUS,
            f"run {newest.get('id')} concluded '{conclusion}' after run "
            f"{older_green[-1].get('id')} succeeded; name the run to ship explicitly",
        )
    raise Refusal(
        R_FAILED,
        f"run {newest.get('id')} concluded '{conclusion or 'unknown'}'",
    )


def assert_fresh(source: RunSource, repo: str, run: dict) -> None:
    """Refuse a run whose artifacts GitHub has expired or never produced.

    `assemble.sh` would fail later on a missing artifact with a less useful
    message; the resolver names it here so the operator re-runs the *build*
    rather than the release.
    """
    artifacts = source.artifacts_for_run(repo, int(run["id"]))
    if not artifacts:
        raise Refusal(R_NO_ARTIFACTS, f"run {run['id']} produced none")
    if not [a for a in artifacts if not a.get("expired")]:
        raise Refusal(R_EXPIRED, f"run {run['id']}: re-run the platform build")


def wait_for(
    source: RunSource,
    repo: str,
    workflow_file: str,
    tag: str,
    commit: str,
    event: str = "push",
    timeout: float = 1800.0,
    interval: float = 15.0,
    clock=time.monotonic,
    sleep=time.sleep,
) -> dict:
    """Poll `bind` until it resolves, the deadline expires, or it refuses hard.

    A build that is still running is the only refusal worth waiting on; every
    other refusal is a wrong-input defect that polling cannot fix, so it
    propagates immediately.
    """
    deadline = clock() + max(0.0, timeout)
    last = ""
    while True:
        runs = source.runs_for_sha(repo, commit, workflow_file)
        try:
            return bind(runs, repo, tag, commit, event)
        except Refusal as e:
            if e.reason != R_IN_PROGRESS:
                raise
            last = e.detail
        now = clock()
        if now >= deadline:
            raise Refusal(
                "timed out waiting for the platform build",
                f"{workflow_file} for {tag}@{commit[:12]}: {last}",
            )
        sleep(max(0.0, min(interval, deadline - now)))


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(description="Resolve the tag's hosted build runs")
    parser.add_argument("--repo", required=True)
    parser.add_argument("--workflow", required=True)
    parser.add_argument("--tag", required=True)
    parser.add_argument("--commit", required=True)
    parser.add_argument("--event", default="push")
    parser.add_argument("--timeout", type=float, default=1800.0)
    parser.add_argument("--interval", type=float, default=15.0)
    parser.add_argument("--gh", default=os.environ.get("GH", "gh"))
    parser.add_argument("--json", action="store_true")
    parser.add_argument(
        "--skip-reads",
        action="store_true",
        help="resolve from the runs payload only (no artifact/ref reads); fixtures",
    )
    args = parser.parse_args(argv)

    source = RunSource(args.gh)
    try:
        if not args.skip_reads and source.branch_shares_tag_name(args.repo, args.tag):
            raise Refusal(
                R_REF_CONFLICT,
                f"refs/heads/{args.tag} exists, so a push of '{args.tag}' cannot be "
                "read as a tag; delete or rename the branch",
            )
        run = wait_for(
            source, args.repo, args.workflow, args.tag, args.commit,
            event=args.event, timeout=args.timeout, interval=args.interval,
        )
        if not args.skip_reads:
            assert_fresh(source, args.repo, run)
    except Refusal as e:
        detail = f": {e.detail}" if e.detail else ""
        print(f"resolve: REFUSED {e.reason}{detail}", file=sys.stderr)
        return REFUSED

    if args.json:
        print(json.dumps(
            {
                "id": run.get("id"),
                "workflow": args.workflow,
                "event": run.get("event"),
                "tag": args.tag,
                "commit": str(run.get("head_sha") or ""),
                "conclusion": run.get("conclusion"),
                "run_number": run.get("run_number"),
            },
            sort_keys=True,
        ))
    else:
        print(run.get("id"))
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
