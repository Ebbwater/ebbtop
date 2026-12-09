#!/usr/bin/env bash
# Read the PUBLIC Store display catalog and report the served version.
#
# Read-only and credential-free: one unauthenticated GET to Microsoft's display
# catalog for the product, then a comparison with the version this release
# claims. It opens no issue and writes nothing anywhere.
#
# The four states are kept apart on purpose, because collapsing them is how a
# release gets reported as live when it is not:
#
#   LIVE                  the catalog serves this exact version
#   PENDING_CERTIFICATION the catalog serves an older version (certification is
#                         Microsoft's to finish; not a failure, not a pass)
#   FAILED                the catalog serves a NEWER version, so this release
#                         cannot be the one being served
#   UNVERIFIED_CATALOG    the catalog could not be read or its shape is unknown
#                         (an outage is NOT a pass)
#
# Exit codes: 0 LIVE, 5 PENDING_CERTIFICATION, 6 FAILED, 4 UNVERIFIED_CATALOG.
#
# Usage:
#   bash deploy/release/verify-catalog.sh --product 9ABCDEFGHIJK --version 0.4.4
#   ... --out evidence/catalog.json
set -uo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
ROOT="$(cd "$HERE/../.." && pwd)"
PRODUCT=""
VERSION=""
OUT=""

log() { echo "verify-catalog: $*"; }
usage() { echo "verify-catalog: $*" >&2; exit 2; }

while [[ $# -gt 0 ]]; do
  case "$1" in
    --product) PRODUCT="${2:?--product needs a value}"; shift ;;
    --version) VERSION="${2:?--version needs a value}"; shift ;;
    --out) OUT="${2:?--out needs a value}"; shift ;;
    -h|--help) sed -n '2,26p' "$0" | sed 's/^# \{0,1\}//'; exit 0 ;;
    *) usage "unknown argument '$1'" ;;
  esac
  shift
done

[[ -n "$PRODUCT" ]] || usage "--product is required"
[[ -n "$VERSION" ]] || usage "--version is required"
[[ "$PRODUCT" =~ ^[A-Z0-9]{12}$ ]] || usage "not a Store product id: $PRODUCT"
[[ "$VERSION" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || usage "not a X.Y.Z version: $VERSION"

# The catalog reader lives with the Store wrapper so there is one definition of
# "which version is served", used by both this script and the publish workflow.
report="$(env -u PYTHONPATH python3 - "$ROOT" "$PRODUCT" "$VERSION" <<'PY'
import sys
sys.path.insert(0, sys.argv[1] + "/deploy/windows/msix")
import store_publish as sp

product, version = sys.argv[2], sys.argv[3]
try:
    payload = sp.fetch_catalog(product)
except sp.PublishError as e:
    print(f"UNVERIFIED_CATALOG  {e}")
    raise SystemExit(4)
reading = sp.classify_catalog(payload, version)
print(f"{reading.state} {reading.version} {reading.detail}".rstrip())
raise SystemExit(sp.CATALOG_EXIT[reading.state])
PY
)"
code=$?
log "$report"

state="${report%% *}"
if [[ -n "$OUT" ]]; then
  mkdir -p "$(dirname "$OUT")"
  OUT="$OUT" PRODUCT="$PRODUCT" VERSION="$VERSION" STATE="$state" \
    REPORT="$report" python3 - > "$OUT" <<'PY'
import json, os
print(json.dumps({
    "schema": "ebbtop.store.catalog/1",
    "product": os.environ["PRODUCT"],
    "expected_version": os.environ["VERSION"],
    "state": os.environ["STATE"],
    "reading": os.environ["REPORT"],
}, indent=2, sort_keys=True))
PY
  log "receipt written to $OUT"
fi

case "$state" in
  LIVE) log "OK: the catalog serves $VERSION" ;;
  PENDING_CERTIFICATION)
    log "PENDING: certification has not finished; this is not a pass and not a failure" ;;
  FAILED) log "FAILED: the catalog does not serve this release" ;;
  *) state=UNVERIFIED_CATALOG; code=4; log "UNVERIFIED: the catalog could not be read" ;;
esac
exit "$code"
