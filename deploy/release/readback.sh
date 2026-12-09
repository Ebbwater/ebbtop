#!/usr/bin/env bash
# Read the PUBLISHED release back from its public URLs and prove the contract.
#
# Everything here is an unauthenticated GET: no token, no `gh`, no API write. It
# is the same reading a user gets, which is the point, "we uploaded it" is not
# evidence; "this URL serves these bytes" is.
#
# What it proves, in order:
#   1. the tag is the latest published release (unless --tag says otherwise)
#   2. the release carries exactly the published set from required_assets.py:
#      no extra file, no missing file
#   3. SHA256SUMS names exactly the hashed members and every listed file's
#      downloaded digest matches its line
#   4. BUILD names this version and commit
#   5. every asset URL answers 200 (and every byte matched, above)
#
# Exit codes: 0 verified; 1 mismatch/refusal; 4 UNVERIFIED (the public listing
# could not be read, which is NOT a pass and NOT a mismatch).
#
# Usage:
#   bash deploy/release/readback.sh --tag v0.4.4
#   bash deploy/release/readback.sh --tag v0.4.4 --repo Ebbwater/ebbtop
#   bash deploy/release/readback.sh --tag v0.4.4 --out evidence/readback.json
set -uo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
ROOT="$(cd "$HERE/../.." && pwd)"
REPO="${EBBTOP_REPO:-Ebbwater/ebbtop}"
TAG=""
OUT=""
WORK=""

log() { echo "readback: $*"; }
die() { echo "readback: FAIL $*" >&2; exit 1; }
unverified() { echo "readback: UNVERIFIED $*" >&2; exit 4; }

cleanup() { [[ -n "$WORK" ]] && rm -rf -- "$WORK"; }
trap cleanup EXIT

while [[ $# -gt 0 ]]; do
  case "$1" in
    --tag) TAG="${2:?--tag needs a value}"; shift ;;
    --repo) REPO="${2:?--repo needs a value}"; shift ;;
    --out) OUT="${2:?--out needs a value}"; shift ;;
    -h|--help) sed -n '2,24p' "$0" | sed 's/^# \{0,1\}//'; exit 0 ;;
    *) die "unknown argument '$1'" ;;
  esac
  shift
done

[[ -n "$TAG" ]] || die "--tag is required"
[[ "$TAG" =~ ^v[0-9]+\.[0-9]+\.[0-9]+$ ]] || die "not a vX.Y.Z tag: $TAG"
VERSION="${TAG#v}"

WORK="$(mktemp -d)"
BASE="https://github.com/$REPO/releases/download/$TAG"
LIST="https://github.com/$REPO/releases/expanded_assets/$TAG"

# --- 1. the tag is what /releases/latest resolves to ----------------------
latest_url="$(curl -sS -o /dev/null -w '%{redirect_url}' --max-time 30 \
  "https://github.com/$REPO/releases/latest" 2>/dev/null)" \
  || unverified "cannot read the latest-release redirect"
latest_tag="${latest_url##*/}"
[[ -n "$latest_tag" ]] || unverified "the latest-release redirect named no tag"
if [[ "$latest_tag" != "$TAG" ]]; then
  die "latest release is $latest_tag, not $TAG"
fi
log "latest release is $TAG"

# --- 2. the published asset listing --------------------------------------
# The unauthenticated listing is the release's own asset panel. Its hrefs are
# the only public statement of what the release carries; a page we cannot parse
# is UNVERIFIED, never "empty" and never a pass.
curl -fsSL --max-time 60 "$LIST" -o "$WORK/list.html" \
  || unverified "cannot read the public asset list at $LIST"
grep -o "href=\"/$REPO/releases/download/$TAG/[^\"]*\"" "$WORK/list.html" \
  | sed -e 's|^href="||' -e 's|"$||' \
  | sed -e "s|^/$REPO/releases/download/$TAG/||" \
  | LC_ALL=C sort -u > "$WORK/listed.txt"
[[ -s "$WORK/listed.txt" ]] \
  || unverified "the public asset list named no assets (unknown page shape); refusing to report a pass"

# --- 3. the contract's published set, from code ---------------------------
env -u PYTHONPATH python3 "$ROOT/deploy/release/required_assets.py" define \
  --version "$VERSION" | LC_ALL=C sort > "$WORK/expected.txt" \
  || die "cannot compute the published set for $VERSION"

if ! diff -u "$WORK/expected.txt" "$WORK/listed.txt" > "$WORK/diff.txt"; then
  missing="$(comm -23 "$WORK/expected.txt" "$WORK/listed.txt" | tr '\n' ' ')"
  extra="$(comm -13 "$WORK/expected.txt" "$WORK/listed.txt" | tr '\n' ' ')"
  die "the published set differs from the contract (missing: ${missing:-none}; extra: ${extra:-none})"
fi
count="$(wc -l < "$WORK/expected.txt")"
log "exactly $count published assets"

# --- 4. download every asset and verify SHA256SUMS -----------------------
mkdir -p "$WORK/dl"
failed=0
while IFS= read -r name; do
  code="$(curl -sSL --max-time 600 -o "$WORK/dl/$name" -w '%{http_code}' \
    "$BASE/$name")" || code="000"
  if [[ "$code" != "200" ]]; then
    echo "readback: FAIL $name answered $code" >&2
    failed=1
    continue
  fi
done < "$WORK/expected.txt"
[[ "$failed" == "0" ]] || exit 1
log "every asset URL answered 200"

sums="$WORK/dl/SHA256SUMS"
[[ -f "$sums" ]] || die "SHA256SUMS was not readable"
( cd "$WORK/dl" && sha256sum --strict --quiet -c SHA256SUMS ) \
  || die "a published asset does not match its SHA256SUMS line"
log "every published asset matches its SHA256SUMS line"

# The sums file must cover exactly the hashed members: a line for a file the
# release does not carry, or a missing line, is a contract break.
grep -o '[^ ]*$' "$sums" | LC_ALL=C sort > "$WORK/summed.txt"
env -u PYTHONPATH python3 - "$ROOT" "$VERSION" > "$WORK/sum_expected.txt" <<'PY'
import sys
sys.path.insert(0, sys.argv[1] + "/deploy/release")
import required_assets as contract
print("\n".join(sorted(contract.hashed_names(sys.argv[2]))))
PY
[[ -s "$WORK/sum_expected.txt" ]] || die "cannot compute the hashed set"
diff -u "$WORK/sum_expected.txt" "$WORK/summed.txt" > /dev/null \
  || die "SHA256SUMS does not name exactly the hashed members"

# --- 5. BUILD names this release -----------------------------------------
grep -qx "version $VERSION" "$WORK/dl/BUILD" \
  || die "BUILD does not name version $VERSION: $(tr '\n' ' ' < "$WORK/dl/BUILD")"
commit="$(sed -n 's/^commit //p' "$WORK/dl/BUILD" | head -n 1)"
[[ -n "$commit" ]] || die "BUILD names no commit"
log "BUILD: version $VERSION, commit $commit"

# --- 6. the receipt ------------------------------------------------------
receipt="$(WORK="$WORK" TAG="$TAG" VERSION="$VERSION" REPO="$REPO" \
  COMMIT="$commit" COUNT="$count" python3 - <<'PY'
import hashlib, json, os, pathlib
work = pathlib.Path(os.environ["WORK"]) / "dl"
assets = {}
for path in sorted(work.iterdir()):
    if path.is_file():
        assets[path.name] = hashlib.sha256(path.read_bytes()).hexdigest()
print(json.dumps({
    "schema": "ebbtop.release.readback/1",
    "repository": os.environ["REPO"],
    "tag": os.environ["TAG"],
    "version": os.environ["VERSION"],
    "build_commit": os.environ["COMMIT"],
    "published_assets": int(os.environ["COUNT"]),
    "assets": assets,
    "verified": True,
}, indent=2, sort_keys=True))
PY
)" || die "cannot write the receipt"

if [[ -n "$OUT" ]]; then
  mkdir -p "$(dirname "$OUT")"
  printf '%s\n' "$receipt" > "$OUT"
  log "receipt written to $OUT"
fi
printf '%s\n' "$receipt"
log "OK $TAG: $count assets, every sha256 matched, every URL 200"
