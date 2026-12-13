#!/usr/bin/env bash
# sign-sums.sh: sign a release SHA256SUMS with the OFFLINE maintainer key.
#
# Gap 5 (signed manifests): the release SHA256SUMS is signed once, on the
# maintainer's machine, with a detached Ed25519 SSH signature
# (ssh-keygen -Y sign). The private key never enters CI, this repo, or any
# workflow secret -- that is the point: a compromised GitHub release entry
# can serve a matching asset+digest, but it cannot forge this signature.
# ebbtop-install.sh verifies it with the pinned public key (RELEASE_SIGNERS)
# using 'ssh-keygen -Y verify' (stock OpenSSH >= 8.0 on Linux and macOS).
#
# This tool is local-only: it makes no network calls and touches no CI.
# Each file is signed to <file>.sig and then SELF-VERIFIED against the
# pinned public key you pass; a self-verify failure exits non-zero and the
# signature must be treated as garbage.
#
# Key ceremony (owner, once -- see docs/SIGNING.md "Offline release signing"):
#
#   # 1. Generate the offline key (passphrase-protected; store the private
#   #    key offline, e.g. encrypted backup media -- NEVER commit it):
#   ssh-keygen -t ed25519 -a 64 -C ebbtop-release@ebbwater.github.io \
#       -f ~/.ssh/ebbtop-release-signing
#
#   # 2. Pin the public key: put this allowed-signers line in
#   #    ebbtop-install.sh (RELEASE_SIGNERS) and publish the fingerprint
#   #    (step 4) in docs/SIGNING.md. REPLACE_AT_KEY_CEREMONY placeholder
#   #    ships until this is done; installs fail closed meanwhile.
#   #    Line shape (ssh-keygen(1) ALLOWED SIGNERS):
#   #      ebbtop-release@ebbwater.github.io \
#   #        namespaces="ebbtop-release@ebbwater.github.io" \
#   #        ssh-ed25519 AAAA...   (from ~/.ssh/ebbtop-release-signing.pub)
#
#   # 3. Per release, after assemble.sh / required_assets.py check passes:
#   bash deploy/release/sign-sums.sh \
#       --key ~/.ssh/ebbtop-release-signing \
#       --pubkey <allowed_signers-file-with-the-pinned-line> \
#       dist/release/SHA256SUMS
#   #    -> dist/release/SHA256SUMS.sig, self-verified. Commit ONLY the .sig
#   #    to deploy/release/signatures/<tag>.sig on main (the publish job
#   #    merges it; nothing after the tag can publish without it).
#
#   # 4. Publish/record the fingerprint for out-of-band comparison:
#   ssh-keygen -l -f ~/.ssh/ebbtop-release-signing.pub
#
# Manual verification by anyone (no EbbTop tooling needed):
#
#   printf '%s\n' '<pinned RELEASE_SIGNERS line>' > allowed_signers
#   ssh-keygen -Y verify -n ebbtop-release@ebbwater.github.io \
#       -I ebbtop-release@ebbwater.github.io \
#       -f allowed_signers -s SHA256SUMS.sig < SHA256SUMS
#   # exit 0 (silence) = good signature by the pinned key.
#
# Usage:
#   bash deploy/release/sign-sums.sh --key <private-key> --pubkey <file> \
#       <SHA256SUMS> [more files...]
#   bash deploy/release/sign-sums.sh --help
#
# Options:
#   --key <path>     offline private key (ssh-keygen -Y sign -f). Required.
#   --pubkey <path>  file holding the pinned allowed-signers line (the same
#                    line as RELEASE_SIGNERS in ebbtop-install.sh), OR a
#                    plain OpenSSH .pub file (ssh-ed25519 AAAA...), which is
#                    wrapped into the allowed-signers shape automatically.
#                    Required; used for the self-verify. The pubkey file is
#                    public material -- it is safe to commit (the repo copy
#                    is the one in ebbtop-install.sh), the private key not.
#   --namespace <ns> signature namespace (default
#                    ebbtop-release@ebbwater.github.io). Must match the
#                    installer pin exactly or verification fails closed.
#   --identity <id>  signer identity for -I at verify time (default: the
#                    namespace value, matching ebbtop-install.sh).
set -euo pipefail

NAMESPACE='ebbtop-release@ebbwater.github.io'
IDENTITY=''
KEY=''
PUBKEY=''
FILES=()

usage() {
  sed -n '2,80p' "$0" | sed 's/^# \{0,1\}//'
}

die() { echo "sign-sums: $*" >&2; exit 1; }
log() { echo "sign-sums: $*"; }

while (( $# )); do
  case "$1" in
    --key) [[ $# -ge 2 && -n "$2" ]] || die "--key needs a path"; KEY="$2"; shift 2 ;;
    --key=*) KEY="${1#*=}"; shift ;;
    --pubkey) [[ $# -ge 2 && -n "$2" ]] || die "--pubkey needs a path"; PUBKEY="$2"; shift 2 ;;
    --pubkey=*) PUBKEY="${1#*=}"; shift ;;
    --namespace) [[ $# -ge 2 && -n "$2" ]] || die "--namespace needs a value"; NAMESPACE="$2"; shift 2 ;;
    --namespace=*) NAMESPACE="${1#*=}"; shift ;;
    --identity) [[ $# -ge 2 && -n "$2" ]] || die "--identity needs a value"; IDENTITY="$2"; shift 2 ;;
    --identity=*) IDENTITY="${1#*=}"; shift ;;
    --help|-h) usage; exit 0 ;;
    -*) die "unknown argument: $1 (see --help)" ;;
    *) FILES+=("$1"); shift ;;
  esac
done

[[ -n "$KEY" ]] || { usage >&2; die "--key is required (the offline private key; it is read locally only, never copied)"; }
[[ -n "$PUBKEY" ]] || die "--pubkey is required (allowed-signers file or .pub file for the self-verify)"
(( ${#FILES[@]} )) || { usage >&2; die "no file to sign: pass the assembled release SHA256SUMS"; }
[[ -f "$KEY" ]] || die "key $KEY does not exist"
[[ -r "$KEY" ]] || die "key $KEY is not readable"
[[ -f "$PUBKEY" ]] || die "pubkey $PUBKEY does not exist"
[[ -r "$PUBKEY" ]] || die "pubkey $PUBKEY is not readable"
command -v ssh-keygen >/dev/null 2>&1 || die "ssh-keygen not found: install openssh-client (provides ssh-keygen -Y sign/verify)"
[[ -n "$IDENTITY" ]] || IDENTITY="$NAMESPACE"

# Refuse to sign with a key inside the checkout: the signing key must live
# outside the repo tree (and is never committed).
ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
KEY_ABS="$(cd "$(dirname "$KEY")" 2>/dev/null && pwd)/$(basename "$KEY")"
case "$KEY_ABS" in
  "$ROOT"/*) die "refusing to use $KEY inside the checkout ($ROOT): the offline signing key must live OUTSIDE the repo and is never committed" ;;
esac

WORK="$(mktemp -d "${TMPDIR:-/tmp}/ebbtop-sign.XXXXXXXX")"
trap 'rm -rf -- "$WORK"' EXIT

# Normalise the pubkey argument to an allowed-signers file. A plain .pub
# line ("ssh-ed25519 AAAA... [comment]") is wrapped with this identity +
# namespace; a line already in allowed-signers shape is used as-is.
SIGNERS="$WORK/allowed_signers"
first_fields="$(awk '{print $1, $2}' "$PUBKEY" | head -n 1)"
case "$first_fields" in
  ssh-ed25519\ *|ssh-rsa\ *|ecdsa-*)
    keytype="$(awk '{print $1}' "$PUBKEY" | head -n 1)"
    keyblob="$(awk '{print $2}' "$PUBKEY" | head -n 1)"
    printf '%s namespaces="%s" %s %s\n' "$IDENTITY" "$NAMESPACE" "$keytype" "$keyblob" > "$SIGNERS"
    ;;
  *)
    cp "$PUBKEY" "$SIGNERS"
    ;;
esac

log "namespace=$NAMESPACE identity=$IDENTITY (local only; no network, no CI)"

for f in "${FILES[@]}"; do
  [[ -f "$f" ]] || die "$f does not exist"
  [[ -r "$f" ]] || die "$f is not readable"
  sig="$f.sig"
  ssh-keygen -Y sign -f "$KEY" -n "$NAMESPACE" "$f" \
    || die "ssh-keygen -Y sign failed for $f (wrong key/passphrase?); nothing is published"
  [[ -f "$sig" ]] || die "signing $f produced no $sig"
  if ! ssh-keygen -Y verify -n "$NAMESPACE" -I "$IDENTITY" -f "$SIGNERS" -s "$sig" < "$f" >"$WORK/verify.log" 2>&1; then
    cat "$WORK/verify.log" >&2 || true
    die "SELF-VERIFY FAILED for $f against $PUBKEY: the signature does not verify under the pinned key -- do not publish $sig"
  fi
  log "signed + self-verified: $sig"
done

log "done. Next: correct fingerprint check, then commit ONLY the .sig:"
log "  ssh-keygen -Y verify -n $NAMESPACE -I $IDENTITY -f <allowed_signers> -s <file>.sig < <file>"
