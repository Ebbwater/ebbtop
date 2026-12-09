#!/usr/bin/env bash
# Build the x86-64 Linux release asset for the agent:
#   dist/ebbtop-agent-linux-x86_64.tar.gz
#
# The binary packaged here is the LOW-GLIBC-FLOOR build produced by
# deploy/linux/build-agent-glibc-floor.sh (target/linux-glibc-floor/release),
# not the plain host `cargo build`: a host build imports GLIBC_2.39 symbols and
# refuses Debian 12, Ubuntu 22.04 and Raspberry Pi OS bookworm. With no
# EBBTOP_AGENT_BIN this script builds that artifact itself and refuses if the
# measured floor is above MAX_GLIBC_FLOOR.
#
# Members are exactly: ebbtop-agent, install-agent.sh, ebbtop-agent.service,
# BUILD, SHA256SUMS. Nothing else is packaged: no agent.env, no token, no key,
# no path, no hostname, no bind address.
#
# The tree must be clean and the binary must be a Linux x86-64 ELF. Both the
# member list and the tarball sha256 are printed. The tarball is reproducible:
# members are sorted, all mtimes are the commit time and tar ids are 0/0.
#
# Usage: bash deploy/linux/package-agent.sh
#   EBBTOP_AGENT_BIN  package this binary instead of the floor build
#                     (used by the test harness to prove the ELF refusals)
#   EBBTOP_FLOOR_IMAGE=1
#                     run INSIDE the pinned bullseye image (the release
#                     workflow's container job): builds the floor artifact with
#                     the image's own toolchain, never with podman, and refuses
#                     when the host is not that image. See floor_image_guard.
#   --check-floor-image
#                     run only the guard, then exit: proves whether this process
#                     is inside the pinned floor image.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
cd "$ROOT"

NAME=ebbtop-agent-linux-x86_64
TARGET_TRIPLE=x86_64-unknown-linux-gnu
# The floor this artifact promises. Debian 11 / Ubuntu 20.04 ship 2.31, so a
# package built against it installs on every glibc host from 2020 onward.
MAX_GLIBC_FLOOR="${EBBTOP_MAX_GLIBC_FLOOR:-2.31}"
# build-agent-glibc-floor.sh always writes under $ROOT/target, whatever
# CARGO_TARGET_DIR says, so read it from there (a mismatch used to die with "the
# floor build did not produce").
FLOOR_TARGET_DIR="$ROOT/target/linux-glibc-floor"
DIST="$ROOT/dist"
BIN="${EBBTOP_AGENT_BIN:-$FLOOR_TARGET_DIR/release/ebbtop-agent}"
MEMBERS=(BUILD SHA256SUMS ebbtop-agent ebbtop-agent.service install-agent.sh THIRD-PARTY-NOTICES)
PAYLOAD=(BUILD ebbtop-agent ebbtop-agent.service THIRD-PARTY-NOTICES)
# The image the release path builds inside, pinned by digest so the C library
# cannot move. Kept byte-identical to build-agent-glibc-floor.sh's pin.
FLOOR_IMAGE='docker.io/library/rust:1-slim-bullseye@sha256:edaba24b1c1f5e231b76d65619b76610bf531f1aced9b31a7552b8f855f193dd'
# Debian release the pinned image is built from.
FLOOR_DEBIAN_VERSION="11"

log() { echo "package-agent: $*"; }
die() { echo "package-agent: $*" >&2; exit 1; }

# --- floor-image guard ------------------------------------------------------
# In the release workflow the assembly job runs *inside* the pinned image, so
# there is no podman (nested podman is not available on the runner and must not
# be assumed). Skipping podman removes the containment that made the floor
# meaningful, so the containment is replaced by a measurement: build only when
# this process can prove it is that image.
#
# The proof is the property, not a label: the Debian release in os-release AND
# the glibc the dynamic loader reports. A host that merely sets a variable is
# refused, and so is a newer bullseye tag that has moved to a newer libc.
# Compare the complete version, not its first component: 2.31 vs 2.4 sorts as
# 2.31 > 2.4 under `sort -V`, and a false pass here is what makes an install
# fail at load time on the host.
floor_le() {
  [[ "$1" == "$2" ]] && return 0
  [[ "$(printf '%s\n%s\n' "$2" "$1" | sort -V | head -n 1)" == "$1" ]]
}

floor_image_guard() {
  local os_id="" os_ver="" libc=""

  if [[ -r /etc/os-release ]]; then
    os_id="$(sed -n 's/^ID="\{0,1\}\([^" ]*\)"\{0,1\}$/\1/p' /etc/os-release | head -n 1)"
    os_ver="$(sed -n 's/^VERSION_ID="\{0,1\}\([^" ]*\)"\{0,1\}$/\1/p' /etc/os-release | head -n 1)"
  fi
  # `getconf GNU_LIBC_VERSION` prints exactly "glibc 2.31". Prefer it: parsing
  # `ldd --version` is where a whole version can be truncated into a plausible
  # one (Debian's line is "ldd (Debian GLIBC 2.31-13+deb11u13) 2.31" and a
  # greedy pattern reads "31"), and a truncated floor silently raises the bar.
  libc="$(getconf GNU_LIBC_VERSION 2>/dev/null | awk '{print $2}')"
  if [[ -z "$libc" ]]; then
    libc="$(ldd --version 2>/dev/null | awk 'NR == 1 {print $NF}')"
  fi
  [[ "$libc" =~ ^[0-9]+(\.[0-9]+)+$ ]] \
    || die "refusing to build: cannot measure this host's glibc (read '${libc:-nothing}'), so its floor is unknown"

  if [[ "$os_id" != "debian" || "$os_ver" != "$FLOOR_DEBIAN_VERSION" ]]; then
    die "refusing to build: this host is not the pinned bullseye image
  (expected debian $FLOOR_DEBIAN_VERSION, found '${os_id:-unknown} ${os_ver:-unknown}').
  The floor artifact may only be built inside
  $FLOOR_IMAGE
  Run it locally with: bash deploy/linux/build-agent-glibc-floor.sh (rootless podman)"
  fi
  if ! floor_le "$libc" "$MAX_GLIBC_FLOOR"; then
    die "refusing to build: this host has glibc $libc, above the $MAX_GLIBC_FLOOR floor.
  Debian bullseye ships 2.31; a newer libc means this is not the pinned image."
  fi
  # The image records which pin it is, so a future retag is visible in the log.
  log "floor image OK: debian $os_ver, glibc $libc <= $MAX_GLIBC_FLOOR"
  log "pinned image: $FLOOR_IMAGE"
}

floor_le() {
  [[ "$1" == "$2" ]] && return 0
  [[ "$(printf '%s\n%s\n' "$2" "$1" | sort -V | head -n 1)" == "$1" ]]
}

# `--check-floor-image` runs the guard alone, before the dirty-tree gate: it
# answers "is this host the pinned image?" without building, which is both the
# workflow's cheap preflight and the rehearsal's negative control.
if [[ "${1:-}" == "--check-floor-image" ]]; then
  floor_image_guard
  echo "package-agent: floor image check passed"
  exit 0
fi

# --- source must be a committed tree ---------------------------------------
command -v git >/dev/null 2>&1 || die "git is required to record the commit in BUILD"
git rev-parse --is-inside-work-tree >/dev/null 2>&1 || die "$ROOT is not a git work tree"
if [[ -n "$(git status --porcelain --untracked-files=no)" ]]; then
  git status --short --untracked-files=no >&2
  die "refusing to package a dirty tree: commit the changes above first"
fi
COMMIT="$(git rev-parse HEAD)"
EPOCH="$(git log -1 --format=%ct)"

[ -d deploy/linux ] || die "deploy/linux is missing"

# --- binary ----------------------------------------------------------------
# Always (re)build unless a binary is named explicitly: a floor binary left in
# target/ from an earlier commit would otherwise be packaged under this
# commit's BUILD stamp. The container build is incremental, so a rebuild of an
# unchanged tree is quick.
if [[ "${EBBTOP_FLOOR_IMAGE:-0}" == "1" ]]; then
  # Inside the pinned image: the toolchain and libc ARE the floor, so the build
  # is a plain cargo build with no podman anywhere. The guard is what replaces
  # the containment podman used to provide.
  floor_image_guard
  [[ -n "${CARGO_TARGET_DIR:-}" ]] \
    && die "CARGO_TARGET_DIR=$CARGO_TARGET_DIR would redirect the floor output; unset it"
  log "building the low-glibc-floor artifact with this image's toolchain"
  cargo build --release --locked -p ebbtop-agent \
    --no-default-features --features gpu,podman-db \
    --target-dir "$FLOOR_TARGET_DIR" >&2
elif [[ -n "${EBBTOP_AGENT_BIN:-}" ]]; then
  [[ -f "$BIN" ]] || die "EBBTOP_AGENT_BIN=$BIN does not exist"
else
  log "building the low-glibc-floor artifact"
  bash "$ROOT/deploy/linux/build-agent-glibc-floor.sh" >&2
  [[ -x "$BIN" ]] || die "the floor build did not produce $BIN"
fi
[ -x "$BIN" ] || die "$BIN is not executable"

is_elf() { [ "$(head -c 4 "$1" | od -An -tx1 | tr -d ' \n')" = "7f454c46" ]; }
is_elf "$BIN" || die "refusing to package $BIN: not an ELF file"

command -v readelf >/dev/null 2>&1 || die "readelf (binutils) is required for the ELF checks"
ELF_CLASS="$(readelf -h "$BIN" | sed -n 's/^ *Class: *//p')"
ELF_MACHINE="$(readelf -h "$BIN" | sed -n 's/^ *Machine: *//p')"
INTERP="$(readelf -l "$BIN" | sed -n 's/.*interpreter: *\([^]]*\)].*/\1/p' | head -n 1)"
[[ "$ELF_CLASS" == ELF64 ]] || die "wrong ELF class for $TARGET_TRIPLE: $ELF_CLASS"
[[ "$ELF_MACHINE" == "Advanced Micro Devices X86-64" ]] \
  || die "wrong ELF machine for $TARGET_TRIPLE: $ELF_MACHINE"
[[ "$INTERP" == *"/ld-linux-x86-64.so.2" ]] \
  || die "target mismatch for $TARGET_TRIPLE: interpreter '${INTERP:-none}'"

command -v objdump >/dev/null 2>&1 || die "objdump (binutils) is required for the GLIBC floor"
GLIBC_FLOOR="$(objdump -T "$BIN" | grep -o 'GLIBC_[0-9.]*' | sort -Vu | tail -n 1)"
[[ -n "$GLIBC_FLOOR" ]] || die "cannot measure the GLIBC_* symbol version floor of $BIN"

# The floor is a shipped claim: the installer gate and the README advertise it,
# so a binary that needs a newer C library must not be packaged as this asset.
floor_le "${GLIBC_FLOOR#GLIBC_}" "$MAX_GLIBC_FLOOR" \
  || die "refusing to package $BIN: it needs glibc ${GLIBC_FLOOR#GLIBC_}, above the $MAX_GLIBC_FLOOR floor this release promises.
  A host build (cargo build --release) imports this host's glibc. Build the
  low-floor artifact instead: bash deploy/linux/build-agent-glibc-floor.sh"

# The release agent must carry the podman db reader (the `podman-db` feature):
# `--no-default-features` on a build line silently drops it, and the shipped
# agent then cannot name rootless containers under its own hardened unit. The
# reader's query is a literal in the binary, so its absence is detectable.
if [ "${EBBTOP_ALLOW_NO_PODMAN_DB:-0}" != 1 ] && ! grep -aq 'PRAGMA query_only = ON' "$BIN"; then
  die "$BIN was built without the podman-db feature (no db reader inside); rebuild with --features gpu,podman-db"
fi

VERSION="$("$BIN" --version | awk '{print $2}')"
[[ -n "$VERSION" ]] || die "refusing to package $BIN: --version printed no version"
WANT_VERSION="$(sed -n 's/^version = "\(.*\)"$/\1/p' "$ROOT/Cargo.toml" | head -n 1)"
[[ "$VERSION" == "$WANT_VERSION" ]] \
  || die "refusing to package $BIN: it reports version $VERSION, but this tree is $WANT_VERSION (a stale build?)"

# --- stage ----------------------------------------------------------------
mkdir -p "$DIST"
stage="$(mktemp -d "$DIST/.stage.XXXXXXXX")"
trap 'rm -rf -- "$stage"' EXIT
install -m 755 "$BIN" "$stage/ebbtop-agent"
install -m 755 "$ROOT/deploy/install-agent.sh" "$stage/install-agent.sh"
install -m 644 "$ROOT/deploy/ebbtop-agent.service" "$stage/ebbtop-agent.service"
# License attribution for the crates compiled into the binary (cargo-about;
# regenerate in the same commit as any dependency change).
install -m 644 "$ROOT/THIRD-PARTY-NOTICES" "$stage/THIRD-PARTY-NOTICES"

# BUILD is self-describing metadata: version and commit, nothing host-specific.
{
  echo "name=ebbtop-agent"
  echo "version=$VERSION"
  echo "commit=$COMMIT"
  echo "target=$TARGET_TRIPLE"
  echo "glibc_floor=${GLIBC_FLOOR#GLIBC_}"
} > "$stage/BUILD"
chmod 644 "$stage/BUILD"

( cd "$stage" && sha256sum "${PAYLOAD[@]}" > SHA256SUMS && sha256sum --strict --quiet -c SHA256SUMS ) \
  || die "staged checksums do not verify"

# --- archive --------------------------------------------------------------
archive="$DIST/$NAME.tar.gz"
out="$(mktemp "$DIST/.$NAME.XXXXXXXX")"
tar --sort=name --mtime="@$EPOCH" --owner=0 --group=0 --numeric-owner \
    --format=gnu -czf "$out" -C "$stage" "${MEMBERS[@]}"
chmod 644 "$out"
mv -f -- "$out" "$archive"

# --- prove the archive is what we claim -----------------------------------
mapfile -t actual < <(tar -tzf "$archive" | LC_ALL=C sort)
mapfile -t expected < <(printf '%s\n' "${MEMBERS[@]}" | LC_ALL=C sort)
[[ "${actual[*]}" == "${expected[*]}" ]] \
  || die "archive member set mismatch: ${actual[*]}"
[[ "$(tar -xzOf "$archive" SHA256SUMS | grep -c 'ebbtop-agent$')" == "1" ]] \
  || die "SHA256SUMS in the archive does not name exactly one ebbtop-agent binary"
if tar -tzf "$archive" | grep -Eq '(\.env$|\.token$|\.pem$|\.key$|/id_)'; then
  die "archive carries a secret-shaped member"
fi
tar -xzOf "$archive" BUILD | grep -qx "commit=$COMMIT" || die "BUILD in the archive lost the commit"
tar -xzOf "$archive" BUILD | grep -qx "version=$VERSION" || die "BUILD in the archive lost the version"

size="$(stat -c %s "$archive")"
digest="$(sha256sum "$archive" | cut -d' ' -f1)"
echo "package-agent: wrote $archive"
echo "package-agent: size $size bytes"
echo "package-agent: sha256 $digest"
echo "package-agent: glibc floor $GLIBC_FLOOR (measured with objdump -T)"
echo "package-agent: version $VERSION commit $COMMIT target $TARGET_TRIPLE"
echo "package-agent: members: ${MEMBERS[*]}"
