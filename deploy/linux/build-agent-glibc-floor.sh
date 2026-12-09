#!/usr/bin/env bash
# Build the RELEASE x86-64 Linux agent binary against an old glibc.
#
# Why this exists: the release binary is dynamically linked, so the newest
# `GLIBC_*` symbol version it imports is the oldest C library a host may have.
# A build on this host's glibc produced GLIBC_2.39 symbols, which refused
# Debian 12 (2.36), Ubuntu 22.04 (2.35) and Raspberry Pi OS bookworm (2.36)
# before the installer could install anything. The fix is to link against an
# older libc, so the build runs inside a pinned rootless-podman image whose
# glibc is the floor we advertise.
#
# A static musl build is NOT the answer and this script refuses to pretend it
# is: measure it with
#   rustc --target x86_64-unknown-linux-musl -o /tmp/d /tmp/d.rs   # dlopen lib
#   /tmp/d      # => "Dynamic loading not supported"
# A static musl binary cannot dlopen libnvidia-ml.so.1, so GPU collection
# silently returns nothing while everything else still works. That is worse
# than an honest refusal, so the artifact ships as a glibc build with a low
# floor.
#
# Output: target/linux-glibc-floor/release/ebbtop-agent
#
# Usage: bash deploy/linux/build-agent-glibc-floor.sh
#   --host            build with the host toolchain instead of the container.
#                     Only for a compile check: the floor is then whatever
#                     this host has, package-agent.sh refuses to package it.
#   --image <ref>     override the pinned build image (testing only)
#
# Env:
#   EBBTOP_MAX_GLIBC_FLOOR  the floor the artifact must not exceed (default
#                           2.31, the glibc of the pinned build image)
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
cd "$ROOT"

# Pinned by digest: the tag `rust:1-slim-bullseye` moves when the tag is
# repointed, and the whole point here is a glibc that does not move. Debian 11
# ships glibc 2.31, which covers Debian 11+, Ubuntu 20.04+ and Fedora 32+.
BUILD_IMAGE='docker.io/library/rust:1-slim-bullseye@sha256:edaba24b1c1f5e231b76d65619b76610bf531f1aced9b31a7552b8f855f193dd'
MAX_FLOOR="${EBBTOP_MAX_GLIBC_FLOOR:-2.31}"
TARGET_DIR="$ROOT/target/linux-glibc-floor"
BIN="$TARGET_DIR/release/ebbtop-agent"
CARGO_HOME_VOLUME="ebbtop-glibc-floor-cargo"
# podman-db: name rootless containers from podman's storage db (read-only) when
# the hardened unit stops `podman ps`; --no-default-features would drop it.
CARGO_LINE=(cargo build --release --locked -p ebbtop-agent --no-default-features --features gpu,podman-db)

MODE=container
while [[ $# -gt 0 ]]; do
  case "$1" in
    --host) MODE=host ;;
    --image) BUILD_IMAGE="${2:?--image needs a value}"; shift ;;
    -h|--help) sed -n '2,40p' "$0" | sed 's/^# \{0,1\}//'; exit 0 ;;
    *) echo "build-agent-glibc-floor: unknown argument '$1'" >&2; exit 2 ;;
  esac
  shift
done

log() { echo "build-agent-glibc-floor: $*"; }
die() { echo "build-agent-glibc-floor: $*" >&2; exit 1; }

command -v objdump >/dev/null 2>&1 || die "objdump (binutils) is required to measure the GLIBC floor"

# version_ge <have> <need>
version_ge() {
  [[ "$1" == "$2" ]] && return 0
  [[ "$(printf '%s\n%s\n' "$2" "$1" | sort -V | head -n 1)" == "$2" ]]
}

floor_of() { objdump -T "$1" | grep -o 'GLIBC_[0-9.]*' | sort -Vu | tail -n 1; }

mkdir -p "$TARGET_DIR"

if [[ "$MODE" == host ]]; then
  log "HOST build requested: the resulting binary is NOT releasable"
  log "the floor will be this host's glibc, and package-agent.sh will refuse it"
  [[ -n "${CARGO_TARGET_DIR:-}" ]] && die "CARGO_TARGET_DIR=$CARGO_TARGET_DIR would redirect the output; unset it"
  "${CARGO_LINE[@]}" --target-dir "$TARGET_DIR" >&2
else
  command -v podman >/dev/null 2>&1 \
    || die "rootless podman is required for the release build (it supplies the old glibc). Use --host only for a compile check."
  log "building in $BUILD_IMAGE"
  # --userns=keep-id keeps every file this writes owned by the invoking user,
  # so target/ is never left root-owned. The CARGO_HOME volume caches the
  # registry across runs; the first cold build pulls ~180 crates.
  podman run --rm --userns=keep-id \
    -v "$ROOT":/w:z \
    -v "$CARGO_HOME_VOLUME":/usr/local/cargo \
    -w /w \
    -e CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-4}" \
    -e RUSTFLAGS="--remap-path-prefix=/usr/local/cargo=/cargo --remap-path-prefix=/w=/build/ebbtop --remap-path-prefix=/usr/local/rustup=/rust" \
    "$BUILD_IMAGE" "${CARGO_LINE[@]}" --target-dir /w/target/linux-glibc-floor >&2
fi

[[ -x "$BIN" ]] || die "no binary at $BIN after the build"
FLOOR="$(floor_of "$BIN")"
[[ -n "$FLOOR" ]] || die "cannot measure the GLIBC_* symbol floor of $BIN"
FLOOR_NUM="${FLOOR#GLIBC_}"

log "$BIN"
log "version $("$BIN" --version | awk '{print $2}')"
log "glibc floor $FLOOR (measured with objdump -T)"
if ! version_ge "$MAX_FLOOR" "$FLOOR_NUM"; then
  die "the built binary needs glibc $FLOOR_NUM, above the $MAX_FLOOR floor this script promises.
  The build did not run against the old C library (a --host build, a repointed
  image tag, or a stale target/linux-glibc-floor). Remove $TARGET_DIR and rerun."
fi
log "floor check: $FLOOR_NUM <= $MAX_FLOOR"
