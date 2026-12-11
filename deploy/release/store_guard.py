#!/usr/bin/env python3
"""One guarded Store submission, decided against a durable exclusive intent.

The problem this solves. A Store submit is a single non-idempotent mutation:
`msstore submission publish` commits a package into Microsoft certification, and
Microsoft's own guidance is that a repeated commit of the same package creates a
second submission. A workflow that simply calls it can therefore submit twice
for one release, in two ordinary ways:

  * the step is retried (by a workflow re-run, by the operator, or by a
    re-dispatch of the recovery input), or
  * the process dies after Microsoft accepted the commit but before the result
    was recorded anywhere, so the next run has no way to know.

A run artifact cannot answer either question: artifacts expire, and a re-run of
the same workflow writes a fresh one. A product-level status cannot answer them
either: "Certification" says a submission exists, not *which* release it is.

So the decision is made against an INTENT that is written durably, before the
first mutation, into a place that outlives the run and refuses a second writer:

    refs/ebbtop-store/intent/<tag>   -> a commit holding intent.json
    refs/ebbtop-store/result/<tag>   -> a commit holding result.json

A git ref is the durable authority here because creating one is *atomic and
exclusive* on the server: `POST /git/refs` succeeds for exactly one writer and
returns 422 for every other, and a ref is a permanent, exact-bytes record that
no run, cache eviction or artifact expiry can recycle. Two facts follow, and
both are what the release needs:

  * the intent names tag, commit, product and MSIX digest, so "an intent exists
    for this tag" is an exact-release fact rather than a guess, and
  * a second invoker that loses the create race reads the winner's intent back
    and compares it byte for byte. Same intent -> no mutation. Different intent
    -> foreign state, stop.

The decision table (exhaustive; anything not listed refuses):

    no intent, status NOT_SUBMITTED          -> SUBMIT (after claiming intent)
    no intent, status Published and the      -> SUBMIT (after claiming intent):
      catalog serves an older version,        Published is the previous
      not yet this release                    submission's closed state, which
                                                the publisher requires; the
                                                catalog line proves this release
                                                is not the one already served
    no intent, status Published and the      -> STOP: this release may already
      catalog already serves this release     be live with no intent recorded
    no intent, status Published with no      -> STOP: without the catalog half
      readable catalog line                   of the read, Published cannot be
                                                told apart from an unrecorded
                                                submission of this release
    no intent, status anything else          -> STOP: a submission we did not
                                                record exists; a human reconciles
    intent ours, no result, status NOT_SUBMITTED
                                             -> STOP: an earlier attempt may have
                                                mutated and died before recording;
                                                NEVER re-submit automatically
    intent ours, no result, product status   -> STOP: reconcile the exact submission
    intent ours, result ACCEPTED/Published   -> NOOP
    intent ours, result FAILED               -> STOP: terminal
    intent foreign                           -> STOP: another release owns the tag

`--interrupt-after-submit` is a fixture hook: it runs the mutation, then exits
before writing the result, which is exactly the crash this design must survive.

`--diagnose` is the recovery path's only preflight. It runs the SAME receipt
check, status read and ledger read as a real attempt, prints the decision the
design would take, and then stops: no intent is claimed, no result is written,
no mutation is run. It exists because a "dry run" that quietly took a different
code path would prove nothing about the path it claims to rehearse. `SUBMIT`
reads as `WOULD_SUBMIT` here, so a reader cannot mistake a diagnosis for a
submission, and a refusal still exits 2 in diagnostic mode.

Usage:
  store_guard.py --repo R --product P --tag v0.5.0 --commit SHA
      --msix-sha256 HEX --receipt receipt.json
      [--status-output FILE] [--ledger-namespace REFS]
      [--gh gh] [--json-out FILE] [--mutate-cmd "..." | --diagnose]
      [--interrupt-after-submit]

Exit codes: 0 NOOP or SUBMIT happened (0 also for a clean --diagnose),
2 REFUSED/STOP, 3 mutation-needed but the intent could not be persisted
(fail closed, nothing mutated).
"""

from __future__ import annotations

import argparse
import base64
import json
import os
import re
import subprocess
import sys
from dataclasses import dataclass
from pathlib import Path

INTENT_SCHEMA = "ebbtop.store.intent/1"
RESULT_SCHEMA = "ebbtop.store.result/1"
RECEIPT_SCHEMA = "ebbtop.release.receipt/1"
DEFAULT_NAMESPACE = "refs/ebbtop-store"

SHA_RE = re.compile(r"^[0-9a-f]{40}$")
DIGEST_RE = re.compile(r"^[0-9a-f]{64}$")

STOP = 2
CANNOT_PERSIST = 3

# The four release states the verifier must keep apart. SUBMIT/NOOP are
# decisions, not states; these are what the catalog and Partner Center can say.
PENDING_CERTIFICATION = "PENDING_CERTIFICATION"
LIVE = "LIVE"
FAILED = "FAILED"
UNVERIFIED_CATALOG = "UNVERIFIED_CATALOG"


class Stop(Exception):
    """A human must reconcile; nothing was mutated by this process."""

    def __init__(self, decision: str, reason: str, detail: str = "") -> None:
        super().__init__(reason)
        self.decision = decision
        self.reason = reason
        self.detail = detail


@dataclass
class Ledger:
    """A durable, exclusive, exactly-bound record store backed by git refs."""

    gh: str
    repo: str
    namespace: str = DEFAULT_NAMESPACE
    env: dict | None = None

    def ref(self, kind: str, tag: str) -> str:
        return f"{self.namespace}/{kind}/{tag}"

    # -- reads ------------------------------------------------------------
    def _ls_remote_sha(self, ref: str) -> str:
        """Resolve a ref over the git protocol, or '' when it is absent.

        The REST get-a-ref endpoint only serves heads and tags: for a
        custom ref under refs/ebbtop-store/ it answers 404 even when
        the ref exists (verified against the live v0.5.0 refs, which
        `git ls-remote` lists while the REST read misses them). The
        git protocol has no such restriction, and the workflow runs
        inside a checkout whose origin is this repository.
        """
        try:
            proc = subprocess.run(
                ["git", "ls-remote", "origin", ref],
                check=False, capture_output=True, text=True,
                env=self.env if self.env is not None else dict(os.environ),
            )
        except OSError:
            return ""
        if proc.returncode != 0:
            return ""
        for line in proc.stdout.splitlines():
            parts = line.split()
            if len(parts) >= 2 and parts[1] == ref:
                return parts[0]
        return ""

    def read(self, kind: str, tag: str) -> dict | None:
        """Return the stored document, or None when the ref does not exist."""
        ref = self.ref(kind, tag)
        status, payload = self._get(f"repos/{self.repo}/git/ref/{ref}")
        if status == 404:
            # Absent, or a custom ref the REST endpoint cannot see:
            # only the git protocol can tell those apart.
            commit_sha = self._ls_remote_sha(ref)
            if not commit_sha:
                return None
            payload = {"object": {"sha": commit_sha}}
        _found = payload if isinstance(payload, dict) else {}
        commit_sha = str((_found.get("object") or {}).get("sha") or "")
        if not commit_sha:
            raise Stop("REFUSE_LEDGER_UNREADABLE", f"{ref} has no object sha")
        _s, commit = self._get(f"repos/{self.repo}/git/commits/{commit_sha}")
        tree_sha = str((commit.get("tree") or {}).get("sha") or "")
        if not tree_sha:
            raise Stop("REFUSE_LEDGER_UNREADABLE", f"{ref}: commit has no tree")
        _s, tree = self._get(f"repos/{self.repo}/git/trees/{tree_sha}")
        entries = [e for e in (tree.get("tree") or []) if e.get("type") == "blob"]
        if len(entries) != 1:
            raise Stop(
                "REFUSE_LEDGER_UNREADABLE",
                f"{ref} must hold exactly one document, found {len(entries)}",
            )
        blob_sha = str(entries[0].get("sha") or "")
        _s, blob = self._get(f"repos/{self.repo}/git/blobs/{blob_sha}")
        raw = base64.b64decode(str(blob.get("content") or "").encode("ascii")
                               ) if blob.get("encoding") == "base64" else b""
        if not raw:
            raise Stop("REFUSE_LEDGER_UNREADABLE", f"{ref}: empty blob")
        try:
            document = json.loads(raw)
        except json.JSONDecodeError as e:
            raise Stop("REFUSE_LEDGER_UNREADABLE", f"{ref}: {e}") from e
        document["_ref"] = ref
        document["_sha"] = blob_sha
        return document

    # -- the exclusive write ---------------------------------------------
    def claim(self, kind: str, tag: str, document: dict) -> tuple[bool, dict | None]:
        """Create the ref atomically. Returns (created, existing document).

        `created=True` means this process is the only writer. `created=False`
        means someone got there first and the caller must reconcile their
        document, never overwrite it.
        """
        ref = self.ref(kind, tag)
        raw = (json.dumps(document, indent=2, sort_keys=True) + "\n").encode()
        _s, blob = self._post(
            f"repos/{self.repo}/git/blobs",
            {"content": raw.decode(), "encoding": "utf-8"},
        )
        _s, tree = self._post(
            f"repos/{self.repo}/git/trees",
            {"tree": [{"path": f"{kind}.json", "mode": "100644",
                       "type": "blob", "sha": blob["sha"]}]},
        )
        _s, commit = self._post(
            f"repos/{self.repo}/git/commits",
            {
                "message": f"ebbtop store {kind} for {tag}",
                "tree": tree["sha"],
                "parents": [],
            },
        )
        status, _payload = self._post(
            f"repos/{self.repo}/git/refs",
            {"ref": ref, "sha": commit["sha"]},
            allow=(422,),
        )
        if status == 422:
            # Lost the race: read the winner and let the caller decide.
            return False, self.read(kind, tag)
        return True, None

    # -- plumbing ---------------------------------------------------------
    def _get(self, path: str) -> tuple[int, dict]:
        status, payload = self._call("GET", path, allow=(404,))
        return status, payload

    def _post(self, path: str, body: dict, allow: tuple[int, ...] = ()) -> tuple[int, dict]:
        return self._call("POST", path, body=body, allow=allow)

    def _call(
        self, method: str, path: str, *, body: dict | None = None,
        allow: tuple[int, ...] = (),
    ) -> tuple[int, dict]:
        argv = [self.gh, "api", "-X", method, path]
        tmp: Path | None = None
        if body is not None:
            tmp = Path(tempfile_path())
            tmp.write_text(json.dumps(body), encoding="utf-8")
            argv.extend(["--input", str(tmp)])
        try:
            proc = subprocess.run(
                argv, check=False, capture_output=True,
                env=self.env if self.env is not None else dict(os.environ),
            )
        finally:
            if tmp is not None:
                tmp.unlink(missing_ok=True)
        if proc.returncode == 0:
            return 200, _json(proc.stdout)
        text = proc.stderr.decode("utf-8", "replace")
        found = re.search(r"HTTP (\d{3})", text)
        http = int(found.group(1)) if found else 0
        if http in allow:
            return http, {}
        last = text.strip().splitlines()[-1] if text.strip() else "no output"
        raise Stop("REFUSE_LEDGER_CALL_FAILED", f"{method} {path}: {last}")


def tempfile_path() -> str:
    import tempfile

    handle, path = tempfile.mkstemp(prefix="ebbtop-ledger-", suffix=".json")
    os.close(handle)
    return path


def _json(raw: bytes) -> dict:
    if not raw.strip():
        return {}
    try:
        value = json.loads(raw)
    except json.JSONDecodeError:
        return {}
    return value if isinstance(value, dict) else {}


# ---------------------------------------------------------------------------
# receipt consumption
# ---------------------------------------------------------------------------
def load_receipt(path: Path, tag: str, commit: str) -> dict:
    """Read the GitHub receipt and bind it to this release exactly."""
    try:
        receipt = json.loads(Path(path).read_text(encoding="utf-8"))
    except (OSError, json.JSONDecodeError) as e:
        raise Stop("REFUSE_RECEIPT", f"cannot read the release receipt: {e}") from e
    if receipt.get("schema") != RECEIPT_SCHEMA:
        raise Stop("REFUSE_RECEIPT", f"receipt schema is {receipt.get('schema')!r}")
    for field, want in (("tag", tag), ("commit", commit)):
        if receipt.get(field) != want:
            raise Stop(
                "REFUSE_RECEIPT",
                f"receipt names {field} {receipt.get(field)!r}, not {want!r}",
            )
    if receipt.get("status") not in ("PUBLISHED", "IDEMPOTENT"):
        raise Stop(
            "REFUSE_RECEIPT",
            f"receipt status is {receipt.get('status')!r}: the GitHub release is not "
            "publicly verified, so no Store submission may follow",
        )
    published = receipt.get("published") or []
    verified = receipt.get("public_verified") or []
    if sorted(published) != sorted(verified):
        raise Stop(
            "REFUSE_RECEIPT",
            "the receipt does not show every published asset verified on its public URL",
        )
    if not receipt.get("workflow_run_id"):
        raise Stop("REFUSE_RECEIPT", "the receipt is not bound to a workflow run")
    return receipt


# ---------------------------------------------------------------------------
# the decision table
# ---------------------------------------------------------------------------
def identity(tag: str, commit: str, product: str, msix_sha256: str) -> dict:
    return {
        "tag": tag,
        "commit": commit,
        "product": product,
        "msix_sha256": msix_sha256,
    }


def same_identity(document: dict | None, want: dict) -> bool:
    if not document:
        return False
    return all(document.get(k) == v for k, v in want.items())


def decide(
    *,
    intent: dict | None,
    result: dict | None,
    status_outcome: str,
    status_word: str,
    want: dict,
    catalog_state: str = "",
    catalog_version: str = "",
    catalog_detail: str = "",
) -> tuple[str, str]:
    """Return (decision, reason). Every branch is named; nothing is implicit."""
    if intent is not None and not same_identity(intent, want):
        return (
            "REFUSE_FOREIGN_INTENT",
            f"an intent for {want['tag']} exists and binds "
            f"commit={intent.get('commit')!r} product={intent.get('product')!r} "
            f"msix={str(intent.get('msix_sha256'))[:12]!r}; this release is "
            f"commit={want['commit']!r} product={want['product']!r} "
            f"msix={want['msix_sha256'][:12]!r}",
        )

    if result is not None and same_identity(result, want):
        outcome = str(result.get("outcome") or "")
        if outcome in ("ACCEPTED", "PUBLISHED"):
            return ("NOOP", f"a recorded result for this exact release is {outcome}"
                            f" ({result.get('status') or '-'})")
        if outcome == "FAILED":
            return ("STOP_TERMINAL_FAILED",
                    f"a recorded result for this exact release is FAILED "
                    f"({result.get('status') or '-'}); a failed submission is never "
                    "re-attempted automatically")
        return ("STOP_UNREADABLE_RESULT",
                f"a recorded result for this exact release has outcome {outcome!r}")

    if intent is None:
        if status_outcome == "NOT_SUBMITTED":
            return ("SUBMIT", "no intent and no submission recorded for this release")
        if status_outcome == "ACCEPTED" and status_word.lower() == "published":
            # Published is the previous submission's closed, live state, and
            # the publisher refuses to open a draft over anything else. It
            # reaches this guard classified ACCEPTED, so without the catalog
            # half of the same status read it is indistinguishable from an
            # unrecorded submission of this release that already published.
            # The catalog version is the only evidence that separates them.
            want_version = (want["tag"][1:] if want["tag"].startswith("v")
                            else want["tag"])
            if (catalog_state == PENDING_CERTIFICATION
                    and catalog_detail.rstrip().endswith(f"not yet {want_version}")):
                return ("SUBMIT",
                        "Partner Center reports the previous submission "
                        f"Published and the catalog serves an older version, "
                        f"not yet {want_version}; no submission of this "
                        "release is in flight and no intent exists")
            if catalog_state == LIVE and catalog_version == want_version:
                return ("STOP_UNRECORDED_SUBMISSION",
                        "Partner Center reports Published and the catalog "
                        f"already serves {want_version}, but no intent was "
                        "ever recorded; a submission we did not author may "
                        "already be live")
            if catalog_state == FAILED:
                return ("STOP_UNRECORDED_SUBMISSION",
                        f"Partner Center reports Published but the catalog "
                        f"serves a version newer than {want_version} "
                        f"({catalog_detail}); this release is superseded "
                        "with no intent recorded")
            return ("STOP_UNREADABLE_STATUS",
                    "Partner Center reports Published but the catalog half of "
                    "the status read cannot prove this release is not "
                    f"already served ({catalog_state or 'no catalog line'})")
        if status_outcome == "ACCEPTED":
            return ("STOP_UNRECORDED_SUBMISSION",
                    f"Partner Center reports {status_word} but no intent was ever "
                    "recorded; a submission we did not author may be in flight")
        if status_outcome == "FAILED":
            return ("STOP_UNRECORDED_FAILURE",
                    f"Partner Center reports {status_word} with no recorded intent")
        return ("STOP_UNREADABLE_STATUS",
                f"Partner Center status is unreadable ({status_word or 'no status line'})")

    # An intent for this exact release exists and no result was recorded: the
    # earlier attempt was interrupted. Reconcile, never re-submit.
    if status_outcome in ("ACCEPTED", "FAILED"):
        return ("STOP_INTERRUPTED_UNBOUND_STATUS",
                "Partner Center status does not identify the exact submission. "
                "Reconcile the recorded intent before another attempt.")
    if status_outcome == "NOT_SUBMITTED":
        return ("STOP_INTERRUPTED_UNRESOLVED",
                "the intent exists with no recorded result and Partner Center shows "
                "no submission: the earlier attempt may have died before or after "
                "the mutation; a human must reconcile before any new write")
    return ("STOP_UNREADABLE_STATUS",
            f"the intent exists and Partner Center status is unreadable "
            f"({status_word or 'no status line'})")


def build_parser() -> argparse.ArgumentParser:
    """The real argument surface. Tests read this rather than a copy of it."""
    parser = argparse.ArgumentParser(description="Guarded Store submission")
    parser.add_argument("--repo", required=True)
    parser.add_argument("--product", required=True)
    parser.add_argument("--tag", required=True)
    parser.add_argument("--commit", required=True)
    parser.add_argument("--msix-sha256", required=True)
    parser.add_argument("--receipt", required=True, type=Path)
    parser.add_argument("--status-output", default=None, type=Path)
    parser.add_argument("--ledger-namespace", default=DEFAULT_NAMESPACE)
    parser.add_argument("--gh", default=os.environ.get("GH", "gh"))
    parser.add_argument("--json-out", default=None, type=Path)
    parser.add_argument("--mutate-cmd", default=None,
                        help="the Store mutation to run (a fixture in rehearsal)")
    parser.add_argument("--diagnose", action="store_true",
                        help="report the decision only: no intent claim, no result, "
                             "no mutation")
    parser.add_argument("--interrupt-after-submit", action="store_true",
                        help="fixture hook: mutate, then die before recording")
    return parser


def main(argv: list[str]) -> int:
    args = build_parser().parse_args(argv)

    if not SHA_RE.fullmatch(args.commit):
        print(f"store-guard: REFUSED commit is not a full sha: {args.commit!r}",
              file=sys.stderr)
        return STOP
    if not DIGEST_RE.fullmatch(args.msix_sha256):
        print(f"store-guard: REFUSED msix sha256 is not a digest", file=sys.stderr)
        return STOP

    out: dict = {"decision": None, "reason": "", "state": None, "mutated": False,
                 "diagnose": bool(args.diagnose)}

    def finish(code: int) -> int:
        if args.json_out is not None:
            Path(args.json_out).parent.mkdir(parents=True, exist_ok=True)
            Path(args.json_out).write_text(
                json.dumps(out, indent=2, sort_keys=True) + "\n", encoding="utf-8"
            )
        return code

    try:
        receipt = load_receipt(args.receipt, args.tag, args.commit)
        want = identity(args.tag, args.commit, args.product, args.msix_sha256)
        if receipt.get("assets", {}).get(_msix_asset_name(args.tag)) != args.msix_sha256:
            raise Stop(
                "REFUSE_RECEIPT",
                "the release receipt's MSIX digest does not match the MSIX this "
                "submission would commit",
            )

        status_outcome, status_word, catalog_state, catalog_version, \
            catalog_detail = read_status(args)
        ledger = Ledger(args.gh, args.repo, args.ledger_namespace)
        intent = ledger.read("intent", args.tag)
        result = ledger.read("result", args.tag)

        decision, reason = decide(
            intent=intent, result=result,
            status_outcome=status_outcome, status_word=status_word, want=want,
            catalog_state=catalog_state, catalog_version=catalog_version,
            catalog_detail=catalog_detail,
        )
        out.update({"decision": decision, "reason": reason})
        if args.diagnose:
            out["state"] = _diagnosed_state(decision, result)
            would = "WOULD_SUBMIT" if decision == "SUBMIT" else decision
            out["would"] = would
            print(f"store-guard: DIAGNOSE {would} {reason}")
            return finish(0 if decision in ("SUBMIT", "NOOP") else STOP)

        if decision in ("REFUSE_FOREIGN_INTENT",):
            raise Stop(decision, reason)
        if decision.startswith("STOP"):
            raise Stop(decision, reason)
        if decision == "NOOP":
            print(f"store-guard: NOOP {reason}")
            return finish(0)

        # decision == SUBMIT: claim the intent BEFORE the mutation.
        document = {
            "schema": INTENT_SCHEMA,
            "created_at": os.environ.get("EBBTOP_NOW", ""),
            **want,
            "release_id": receipt.get("release_id"),
            "release_run_id": receipt.get("workflow_run_id"),
            "release_run_attempt": receipt.get("workflow_run_attempt"),
        }
        created, existing = ledger.claim("intent", args.tag, document)
        if not created:
            if not same_identity(existing, want):
                raise Stop(
                    "REFUSE_FOREIGN_INTENT",
                    "the intent ref was created concurrently by another release: "
                    f"{existing.get('commit') if existing else 'unreadable'}",
                )
            raise Stop(
                "STOP_CONCURRENT_CLAIM",
                "another invoker claimed this release's intent while this one was "
                "starting; it owns the mutation",
            )

        # From here on the intent is durable: a crash leaves a reconcile-able
        # record rather than an invisible write.
        if args.mutate_cmd:
            proc = subprocess.run(args.mutate_cmd, shell=True, check=False)
            if proc.returncode != 0:
                record_result(ledger, want, "FAILED", f"mutate exit {proc.returncode}")
                out.update({"mutated": True, "state": FAILED})
                raise Stop("STOP_MUTATION_FAILED",
                           f"the Store mutation exited {proc.returncode}")
        out["mutated"] = True

        if args.interrupt_after_submit:
            print("store-guard: INTERRUPTED after the mutation, before the result "
                  "was recorded", file=sys.stderr)
            return finish(9)

        record_result(ledger, want, "ACCEPTED", status_word)
        out["state"] = PENDING_CERTIFICATION
        print("store-guard: SUBMIT submitted once; certification is pending")
        return finish(0)

    except Stop as e:
        detail = f": {e.detail}" if e.detail else ""
        out.update({"decision": e.decision, "reason": e.reason, "state": out.get("state")})
        print(f"store-guard: {e.decision} {e.reason}{detail}", file=sys.stderr)
        return finish(CANNOT_PERSIST if e.decision.startswith("REFUSE_LEDGER") else STOP)


def _diagnosed_state(decision: str, result: dict | None) -> str | None:
    """What the catalog/Partner Center says right now, never invented.

    A diagnosis reports the state the guard would leave the release in, and the
    only states it may report are the four the verifier distinguishes.
    """
    if decision == "NOOP":
        outcome = str((result or {}).get("outcome") or "")
        if outcome in ("ACCEPTED", "PUBLISHED"):
            return PENDING_CERTIFICATION
        return FAILED
    return None


def _msix_asset_name(tag: str) -> str:
    return f"EbbTop-{tag[1:]}-x64.msix"


def record_result(ledger: Ledger, want: dict, outcome: str, status_word: str) -> None:
    """Write the durable result to the ledger ref, the only place a result lives.

    There is no alternative sink: a run artifact cannot be the authority for a
    non-idempotent mutation, because it expires and a re-run writes a fresh one.
    """
    document = {
        "schema": RESULT_SCHEMA,
        "outcome": outcome,
        "status": status_word,
        "recorded_at": os.environ.get("EBBTOP_NOW", ""),
        **want,
    }
    created, existing = ledger.claim("result", want["tag"], document)
    if not created and not same_identity(existing, want):
        raise Stop("REFUSE_FOREIGN_RESULT",
                   "a result for this tag belongs to another release")


def read_status(args) -> tuple[str, str, str, str, str]:
    """Read the Partner Center submission status through the publisher wrapper.

    Returns the submission outcome and word, then the catalog half of the
    same read (`CHECK_CATALOG <state> <version> <detail>`, as printed by
    `--check-status --catalog-version`): the catalog state, the served
    version when the state carries one (LIVE), and the detail text
    otherwise. A status file with no catalog line yields empty catalog
    fields, never invented ones.
    """
    if args.status_output is not None:
        text = Path(args.status_output).read_text(encoding="utf-8")
    else:
        raise Stop(
            "STOP_NO_STATUS_SOURCE",
            "no Partner Center status source was supplied; a product-level status "
            "read is required before any decision",
        )
    outcome = "UNREADABLE"
    word = ""
    catalog_state = ""
    catalog_version = ""
    catalog_detail = ""
    for line in text.splitlines():
        parts = line.split()
        if len(parts) >= 2 and parts[0] == "CHECK_STATUS":
            outcome = parts[1]
            word = " ".join(parts[2:])
        elif len(parts) >= 2 and parts[0] == "CHECK_CATALOG":
            catalog_state = parts[1]
            if catalog_state == LIVE and len(parts) >= 3:
                catalog_version = parts[2]
                catalog_detail = " ".join(parts[3:])
            else:
                catalog_version = ""
                catalog_detail = " ".join(parts[2:])
    return outcome, word, catalog_state, catalog_version, catalog_detail


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
