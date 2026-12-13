#!/usr/bin/env bash
# Install or update the ebbtop agent on the monitored host as a systemd
# user service. Idempotent. Keeps an existing token. Prints no secret.
#   ~/ebbtop/deploy/install-agent.sh            install/update + start
#   ~/ebbtop/deploy/install-agent.sh --rollback restore previous binary
#   ./install-agent.sh --prebuilt               install a packaged release
#                                               (no git, cargo or rustc needed)
#   ./install-agent.sh --update                  stage, probe and swap a new
#                                               binary; keep the old one on any
#                                               failure (idempotent) and end
#                                               with one result= line
#   ./install-agent.sh --uninstall [--purge]    stop and remove it again;
#                                               --purge also deletes the token
#                                               and the pairing state
#
# --prebuilt is only valid from an extracted ebbtop-agent-linux-x86_64.tar.gz:
# the binary, unit and manifest are read from this script's own directory.
#
# Required env (fresh install only):
#   EBBTOP_ADDR   address the agent binds (tailnet or LAN IP of this host)
# Optional env:
#   EBBTOP_PORT   port (default 45976)
#   EBBTOP_STATE_DIR  pairing-state dir override at --uninstall --purge time
#                 (default ~/services/ebbtop-agent, pinned into agent.env on
#                 a fresh install; purge also honours a pin already in
#                 agent.env and deletes only pairing.json/clients.json there)
set -euo pipefail
export XDG_RUNTIME_DIR="${XDG_RUNTIME_DIR:-/run/user/$(id -u)}"

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
REPO="$(cd "$SCRIPT_DIR/.." && pwd)"
SVC="$HOME/services/ebbtop-agent"
OLD_SVC="$HOME/services/kmon-agent"
OLD_UNIT="$HOME/.config/systemd/user/kmon-agent.service"
UNIT="$HOME/.config/systemd/user/ebbtop-agent.service"
BIN="$REPO/target/release/ebbtop-agent"
PORT="${EBBTOP_PORT:-45976}"
# Only needed for a fresh install (bind address for agent.env).
ADDR="${EBBTOP_ADDR:-}"
# The unit under test changes while a candidate unit is probed; every helper
# below reads this instead of hardcoding the service name.
SERVICE_UNIT="ebbtop-agent.service"
UPDATE_MODE=0

# --- machine-readable outcome ----------------------------------------------
# A --update run ends with exactly one parsable line on stdout, and the same
# line is journalled:
#   result=rejected-before-swap     nothing was swapped; the host is untouched
#   result=installed version=<v>    the host is at <v> and healthy
#   result=restored version=<v>     the swap failed and <v> runs again
#   result=failed reason=<r>        the previous state could not be restored
# The pushed-upgrade caller reports state from what it observes, so it must be
# able to tell "refused before the swap" from "swapped and restored" from
# "swapped and broken".
UPDATE_RESULT=""
UPDATE_STARTED=0
UPDATE_TMP=""
SWAPPED=0
SWAP_PREV_SHA=""
SWAP_PREV_VER=""
SWAP_HAD_UNIT=0
SWAP_RESTORING=0

usage() {
  cat >&2 <<'USAGE'
usage: install-agent.sh [--prebuilt] [--update | --rollback | --uninstall [--purge]]

  (no argument)  build from source in this checkout and install/update it
  --prebuilt     install the package in this script's directory
                 (ebbtop-agent, ebbtop-agent.service, BUILD, SHA256SUMS);
                 needs no git, cargo or rustc
  --update       a named, idempotent upgrade from that package: stage the
                 candidate, check its version, probe it on loopback, probe the
                 unit, then swap. Any failure restores the previous binary and
                 unit and prints the journal hint. Never upgrades by itself.
                 The last line on stdout is one result the caller can parse:
                 result=rejected-before-swap, result=installed version=<v>,
                 result=restored version=<v>, or result=failed reason=<r>.
  --rollback     restore the previous binary saved as ebbtop-agent.bak
  --uninstall    stop and disable the unit, remove the unit file and the
                 binary; keep ~/services/ebbtop-agent (token and settings)
  --purge        with --uninstall: also delete that directory, which removes
                 the token and the pairing state (pairing.json, clients.json);
                 enrolled clients lose access
USAGE
}

die() { echo "install-agent.sh: $*" >&2; exit 1; }

# Print the one result line and journal the same text. Called once, on the path
# that knows the outcome.
emit_result() {
  UPDATE_RESULT="$1"
  printf '%s\n' "$1"
  journal_note "$1"
}

# EXIT backstop. A --update run that leaves without naming its outcome still
# ends with a result line (an unguarded command or a signal, not a path this
# file knows), a run that had already swapped still tries the restore, and the
# staging directory never survives the run.
cleanup_update() {
  if [[ -n "$UPDATE_TMP" && -d "$UPDATE_TMP" ]]; then rm -rf -- "$UPDATE_TMP"; fi
  if (( UPDATE_STARTED )) && [[ -z "$UPDATE_RESULT" ]]; then
    if (( SWAPPED )) && (( SWAP_RESTORING == 0 )); then
      swap_failed "the update exited before it reported its outcome"
    elif (( SWAPPED )); then
      emit_result "result=failed reason=restore-not-verified"
    else
      emit_result "result=rejected-before-swap"
    fi
  fi
}
trap cleanup_update EXIT

# The version an installed binary reports. Reads `--version` only and never
# starts the agent; it prints 'unknown' instead of failing, so a caller can
# always name the restored release.
installed_version() {
  local out
  out="$("$1" --version 2>/dev/null || true)"
  out="${out##* }"
  printf '%s' "${out:-unknown}"
}

migrate_from_kmon() {
  # One-time move from the pre-rename layout. Keeps token and env.
  if [[ ! -e "$SVC" && -e "$OLD_SVC" ]]; then
    mv "$OLD_SVC" "$SVC"
    echo "migrated $OLD_SVC -> $SVC"
  fi
  if [[ -f "$SVC/kmon.token" && ! -f "$SVC/ebbtop.token" ]]; then
    mv "$SVC/kmon.token" "$SVC/ebbtop.token"
    echo "migrated kmon.token -> ebbtop.token"
  fi
  if [[ -f "$OLD_UNIT" ]]; then
    systemctl --user stop kmon-agent.service 2>/dev/null || true
    systemctl --user disable kmon-agent.service 2>/dev/null || true
    rm -f "$OLD_UNIT"
    echo "retired kmon-agent.service"
  fi
}

# --- prebuilt package path -------------------------------------------------
# The archive carries exactly these five members at its top level.
PKG_MEMBERS=(BUILD SHA256SUMS ebbtop-agent ebbtop-agent.service install-agent.sh THIRD-PARTY-NOTICES)
# SHA256SUMS covers the payload: build metadata, binary and unit.
PKG_SUMMED=(BUILD ebbtop-agent ebbtop-agent.service THIRD-PARTY-NOTICES)

# A bind address must be an IP literal on this host's tailnet/LAN. Wildcard
# and loopback-only addresses are refused: the agent must never listen beyond
# the address the operator configured, and a loopback-only agent cannot be
# reached by the client that monitors this host.
validate_bind() {
  local addr="$1" octet
  case "$addr" in
    "")        die "bind address is empty" ;;
    0.0.0.0|::|::0|0:0:0:0:0:0:0:0|::ffff:0.0.0.0)
               die "refusing bind address '$addr': it listens beyond the configured address" ;;
    127.*|::1|0:0:0:0:0:0:0:1)
               die "refusing bind address '$addr': loopback-only, the client cannot reach it" ;;
  esac
  if [[ "$addr" == *:* ]]; then
    [[ "$addr" =~ ^[0-9A-Fa-f:]+$ ]] || die "invalid bind address '$addr': not an IP literal"
    return 0
  fi
  [[ "$addr" =~ ^([0-9]{1,3})\.([0-9]{1,3})\.([0-9]{1,3})\.([0-9]{1,3})$ ]] \
    || die "invalid bind address '$addr': not an IP literal"
  for octet in "${BASH_REMATCH[@]:1}"; do
    (( 10#$octet <= 255 )) || die "invalid bind address '$addr': octet $octet out of range"
  done
  return 0
}

verify_package() {
  local dir="$1" entry member line name count=0
  local -a entries=()
  local -A seen=()

  # 1. Member set: exactly the five names above, no extra files, no links,
  #    no directories. A partial extraction or a repacked archive is refused
  #    before anything on the host is touched.
  for entry in "$dir"/* "$dir"/.[!.]* "$dir"/..?*; do
    [[ -e "$entry" || -L "$entry" ]] || continue
    entries+=("${entry##*/}")
  done
  if (( ${#entries[@]} != ${#PKG_MEMBERS[@]} )); then
    die "package member set mismatch in $dir: expected ${#PKG_MEMBERS[@]} members (${PKG_MEMBERS[*]}), found ${#entries[@]} (${entries[*]:-none})"
  fi
  for entry in "${entries[@]}"; do
    seen["$entry"]=1
  done
  for member in "${PKG_MEMBERS[@]}"; do
    [[ -n "${seen[$member]:-}" ]] || die "package is missing member '$member' in $dir"
    [[ -f "$dir/$member" && ! -L "$dir/$member" ]] || die "package member '$member' is not a regular file"
  done

  # 2. SHA256SUMS must name exactly the payload files by bare name, so
  #    sha256sum -c can never be pointed at a path outside the package.
  while IFS= read -r line || [[ -n "$line" ]]; do
    [[ -z "$line" ]] && continue
    [[ "$line" =~ ^[0-9a-f]{64}[[:space:]][[:space:]]([A-Za-z0-9._-]+)$ ]] \
      || die "malformed SHA256SUMS line: '$line'"
    name="${BASH_REMATCH[1]}"
    case "$name" in
      BUILD|ebbtop-agent|ebbtop-agent.service|THIRD-PARTY-NOTICES) ;;
      *) die "SHA256SUMS names an unexpected member: '$name'" ;;
    esac
    seen["sum:$name"]=1
    count=$((count + 1))
  done < "$dir/SHA256SUMS"
  (( count == ${#PKG_SUMMED[@]} )) \
    || die "SHA256SUMS must cover exactly ${#PKG_SUMMED[@]} files, found $count"
  for member in "${PKG_SUMMED[@]}"; do
    [[ -n "${seen[sum:$member]:-}" ]] || die "SHA256SUMS does not cover '$member'"
  done
  ( cd "$dir" && sha256sum --strict --quiet -c SHA256SUMS ) \
    || die "package checksum verification failed in $dir (tampered or incomplete archive)"
  echo "verified: SHA256SUMS ok for ${PKG_SUMMED[*]}"

  # 3. The unit must keep the documented contract: agent.env as the only
  #    EnvironmentFile and the installed binary as ExecStart.
  grep -qx 'EnvironmentFile=%h/services/ebbtop-agent/agent.env' "$dir/ebbtop-agent.service" \
    || die "package unit does not carry the expected EnvironmentFile contract"
  grep -q '^ExecStart=%h/services/ebbtop-agent/bin/ebbtop-agent --port [0-9][0-9]*$' "$dir/ebbtop-agent.service" \
    || die "package unit does not start the installed agent binary"
}

# An existing agent.env is read the way systemd reads an EnvironmentFile, and
# only a conservative subset of that grammar is supported. systemd v259
# (src/basic/env-file.c) parses the file as bytes: the whitespace it skips is
# exactly space, TAB, LF and CR; VT (0x0b) and FF (0x0c) are ordinary KEY
# characters; it stops at the first NUL byte; '#' and ';' start a comment; the
# key ends at the first '=' with trailing whitespace removed; an unquoted value
# runs to the end of the line with surrounding whitespace stripped; and a
# repeated key is replaced, so the LAST assignment wins.
#
# bash cannot be used to decide what systemd sees: `read` silently drops NUL
# and `[[:space:]]` is locale-dependent and wider than systemd's class. The
# file is therefore checked as raw bytes first, and only this plain ASCII
# subset is accepted:
#   * TAB, LF, CR and printable ASCII; no NUL, no other control byte and no
#     non-ASCII byte (an NBSP indent is not whitespace to systemd, so it is
#     not whitespace here either);
#   * CR ends a line exactly as systemd treats it;
#   * exactly one plain, unquoted EBBTOP_BIND=<IP literal> assignment, or, for
#     a host installed before the EBBTOP_* rename, exactly one plain, unquoted
#     legacy SOCKTOP_BIND=<IP literal> and no EBBTOP_BIND. The agent reads
#     EBBTOP_BIND first and falls back to SOCKTOP_BIND, so a file with the
#     legacy key alone yields the address the agent will actually bind; the
#     value is validated under the same grammar and the same IP-literal rules.
#     A file carrying BOTH keys is refused as ambiguous: the agent would take
#     EBBTOP_BIND and silently ignore the other, so the two lines could
#     disagree without anyone noticing;
#   * every other line is a '#'/';' comment or a plain KEY=VALUE line whose
#     key matches [A-Za-z_][A-Za-z0-9_]*.
# Duplicates and every form this installer cannot read exactly as systemd
# reads it are refused after package verification and before any write or
# systemctl/ss call, so the address validated here is the address the unit
# loads. agent.env is never rewritten or renamed: accepting the legacy key
# only means the existing bytes are read, not migrated.
env_file_bind() {
  local file="$1" line key raw value lineno=0 bad src_key src_line
  local -a bind_lines=() bind_values=() legacy_lines=() legacy_values=()

  # Raw-byte checks, before any shell parsing. NUL ends systemd's parse, so an
  # EBBTOP_BIND after it would be ignored and the agent would fall back to
  # 0.0.0.0; VT/FF would become part of a key, so systemd would not see
  # EBBTOP_BIND at all.
  if [[ "$(LC_ALL=C tr -dc '\000' < "$file" | wc -c)" -ne 0 ]]; then
    die "unsupported $file: it contains a NUL byte; systemd stops reading an EnvironmentFile there, so EBBTOP_BIND would be ignored and the agent would listen on 0.0.0.0. Remove the NUL byte and keep exactly one plain EBBTOP_BIND=<this host's tailnet/LAN IP> line."
  fi
  bad="$(LC_ALL=C tr -d '\011\012\015\040-\176' < "$file" | od -An -tx1 | tr -d ' \n' | cut -c1-2)"
  if [[ -n "$bad" ]]; then
    die "unsupported $file: the byte 0x$bad is not supported; only printable ASCII, TAB, CR and LF are allowed. systemd treats VT, FF and non-ASCII bytes as part of a key or value, so keep exactly one plain EBBTOP_BIND=<this host's tailnet/LAN IP> line and drop other control or non-ASCII bytes."
  fi

  # CR terminates a line in systemd's parser; read the file the same way.
  while IFS= read -r line || [[ -n "$line" ]]; do
    lineno=$((lineno + 1))
    key="${line#"${line%%[![:blank:]]*}"}"          # leading space/TAB
    [[ -z "$key" ]] && continue                     # empty line
    case "$key" in [\#\;]*) continue ;; esac        # '#' and ';' comments
    [[ "$key" == *=* ]] \
      || die "unsupported line $lineno in $file: a non-comment line without '=' (write KEY=VALUE)"
    raw="${key#*=}"
    key="${key%%=*}"
    key="${key%"${key##*[![:blank:]]}"}"            # trailing space/TAB on the key
    [[ "$key" =~ ^[A-Za-z_][A-Za-z0-9_]*$ ]] \
      || die "unsupported line $lineno in $file: '$key' is not a plain KEY=VALUE assignment"
    case "$key" in
      EBBTOP_BIND)  bind_lines+=("$lineno");   bind_values+=("$raw") ;;
      SOCKTOP_BIND) legacy_lines+=("$lineno"); legacy_values+=("$raw") ;;
    esac
  done < <(LC_ALL=C tr '\r' '\n' < "$file")

  # Both keys at once is ambiguous: the agent prefers EBBTOP_BIND, so the
  # legacy line would be dead weight that can disagree with the live address.
  if (( ${#bind_lines[@]} > 0 && ${#legacy_lines[@]} > 0 )); then
    die "ambiguous $file: it carries both EBBTOP_BIND (line ${bind_lines[*]}) and the legacy SOCKTOP_BIND (line ${legacy_lines[*]}); the agent would use EBBTOP_BIND and ignore the other, so the two lines could disagree. Remove one and re-run."
  fi
  if (( ${#bind_lines[@]} > 1 )); then
    die "ambiguous $file: ${#bind_lines[@]} EBBTOP_BIND assignments (lines ${bind_lines[*]}); systemd applies the last one, so the address the agent binds would depend on line order. Keep exactly one EBBTOP_BIND=<this host's tailnet/LAN IP>."
  fi
  if (( ${#legacy_lines[@]} > 1 )); then
    die "ambiguous $file: ${#legacy_lines[@]} legacy SOCKTOP_BIND assignments (lines ${legacy_lines[*]}); systemd applies the last one, so the address the agent binds would depend on line order. Keep exactly one SOCKTOP_BIND=<this host's tailnet/LAN IP>, or rename it to EBBTOP_BIND."
  fi
  if (( ${#bind_lines[@]} == 0 && ${#legacy_lines[@]} == 0 )); then
    die "existing $file has no EBBTOP_BIND (and no legacy SOCKTOP_BIND); the agent would bind 0.0.0.0. Add EBBTOP_BIND=<this host's tailnet/LAN IP> and re-run."
  fi

  if (( ${#bind_lines[@]} == 1 )); then
    src_key=EBBTOP_BIND
    src_line="${bind_lines[0]}"
    value="${bind_values[0]}"
  else
    # Host installed before the EBBTOP_* rename: same grammar, same rules.
    src_key=SOCKTOP_BIND
    src_line="${legacy_lines[0]}"
    value="${legacy_values[0]}"
  fi

  case "$value" in
    *\"*|*\'*|*\\*)
      die "unsupported $src_key on line $src_line of $file: quoted or escaped values are not supported (systemd would unquote it). Write $src_key=<this host's tailnet/LAN IP>." ;;
  esac
  value="${value#"${value%%[![:blank:]]*}"}"   # systemd skips space/TAB after '='
  value="${value%"${value##*[![:blank:]]}"}"   # and chomps trailing space/TAB
  printf '%s\n' "$value"
}

prebuilt_bind() {
  local addr="" envfile="$SVC/agent.env"
  if [[ -f "$envfile" ]]; then
    # Explicit propagation: bash ignores errexit for an assignment whose
    # command substitution fails, so a refusal there must exit here.
    addr="$(env_file_bind "$envfile")" || exit 1
  else
    [[ -n "$ADDR" ]] || die "fresh install needs EBBTOP_ADDR=this host's tailnet/LAN IP"
    addr="$ADDR"
  fi
  validate_bind "$addr"
  # Reached only once the address is accepted. The file has been proven to hold
  # exactly one of the two bind keys, so "no EBBTOP_BIND line" means the legacy
  # key is what supplied the address. Printed to stderr: stdout carries the
  # address. Informational only - nothing is migrated or rewritten.
  if [[ -f "$envfile" ]] && ! grep -q '^[[:blank:]]*EBBTOP_BIND[[:blank:]]*=' "$envfile"; then
    echo "note: $envfile carries the legacy SOCKTOP_BIND; using it as the bind address ($addr), file left byte-identical" >&2
  fi
  printf '%s\n' "$addr"
}

# --- safe update helpers ----------------------------------------------------
# These are used by --update only. The ordinary install path keeps its
# historical single-check behaviour so the existing fixture harnesses still
# describe it; the named upgrade path is the one that probes before swapping.
journal_hint() {
  echo "journal: journalctl --user -u $SERVICE_UNIT -n 40 --no-pager"
}

# A failed upgrade leaves a line in the journal as well as on the operator's
# terminal. Never includes a token or a candidate's raw payload.
journal_note() {
  if command -v logger >/dev/null 2>&1; then
    logger -t ebbtop-agent-install "$*" 2>/dev/null || true
  fi
}

# WS1: warn-only NVIDIA driver/library agreement note, printed as one
# "gpu:" line (and journalled). Never refuses and never fails an
# install: a host with no NVIDIA device at all installs and monitors
# normally, it just has no GPU panel. EBBTOP_NVML_SYS_VERSION_FILE and
# EBBTOP_NVML_LIB_ROOT are fixture seams (test-install-latest.sh);
# production defaults are /sys/module/nvidia/version and the system
# library directories the agent's own auto-discovery scans. The same
# wording lives in deploy/bootstrap/ebbtop-install.sh (nvidia_note).
gpu_note() {
  local kfile="${EBBTOP_NVML_SYS_VERSION_FILE:-/sys/module/nvidia/version}"
  local libroot="${EBBTOP_NVML_LIB_ROOT:-}"
  local kernel="" installed="" pin="" pinbase="" note=""
  local have_kernel_lib=0 have_any=0 pinned_match=0
  local patterns="" cand="" base="" suffix="" target="" tsuffix=""
  if [[ -r "$kfile" ]]; then
    kernel="$(head -n 1 "$kfile" 2>/dev/null | awk '{print $1}' || true)"
  fi
  if [[ -f "$SVC/agent.env" ]]; then
    pin="$(grep -m1 '^EBBTOP_AGENT_NVML_LIB=' "$SVC/agent.env" 2>/dev/null | cut -d= -f2- || true)"
  fi
  pinbase="${pin##*/}"
  if [[ -n "$libroot" ]]; then
    patterns="$libroot/libnvidia-ml.so.* $libroot/*/libnvidia-ml.so.* $libroot/*/*/libnvidia-ml.so.*"
  else
    patterns="/usr/lib/libnvidia-ml.so.* /usr/lib/*/libnvidia-ml.so.* /usr/lib/*/*/libnvidia-ml.so.* /usr/lib64/libnvidia-ml.so.* /usr/lib64/*/libnvidia-ml.so.* /usr/local/lib/libnvidia-ml.so.* /usr/local/lib64/libnvidia-ml.so.* /usr/lib/nvidia/libnvidia-ml.so.* /lib/libnvidia-ml.so.* /lib/*/libnvidia-ml.so.* /lib64/libnvidia-ml.so.*"
  fi
  for cand in $patterns; do
    [[ -e "$cand" ]] || continue
    case "$cand" in */stubs/*) continue ;; esac
    base="${cand##*/}"
    suffix="${base#libnvidia-ml.so.}"
    [[ "$suffix" != "$base" ]] || continue
    if [[ "$suffix" == "1" ]]; then
      target="$(readlink "$cand" 2>/dev/null || true)"
      tsuffix="${target##*/}"
      tsuffix="${tsuffix#libnvidia-ml.so.}"
      if [[ "$tsuffix" != "1" && "$tsuffix" =~ ^[0-9]+(\.[0-9]+)*$ ]]; then installed="$tsuffix"; fi
      continue
    fi
    [[ "$suffix" =~ ^[0-9]+(\.[0-9]+)*$ ]] || continue
    have_any=1
    if [[ "$suffix" == "$kernel" ]]; then have_kernel_lib=1; fi
    # "installed" is the soname-resolved version when the .so.1
    # symlink was seen; otherwise the first versioned file found.
    if [[ -z "$installed" ]]; then installed="$suffix"; fi
  done
  if [[ -n "$kernel" && -n "$pin" && -e "$pin" && "$pinbase" == "libnvidia-ml.so.$kernel" ]]; then
    have_kernel_lib=1; pinned_match=1; have_any=1
  elif [[ -n "$pin" && -e "$pin" ]]; then
    have_any=1
  fi
  if [[ -z "$kernel" ]]; then
    if (( have_any )) || [[ -n "$installed" ]]; then
      note="userspace NVIDIA library installed (${installed:-unknown}) but no kernel module is loaded: GPU panel empty until a driver loads"
    else
      note="no NVIDIA kernel module or userspace library found: GPU panel empty, other metrics unaffected"
    fi
  elif (( pinned_match )); then
    note="NVIDIA driver $kernel matches pinned libnvidia-ml.so.$kernel"
  elif (( have_kernel_lib )) && [[ "$installed" == "$kernel" ]]; then
    note="NVIDIA driver $kernel matches libnvidia-ml.so.$kernel on disk"
  elif (( have_kernel_lib )); then
    note="driver/library mismatch (kernel $kernel, installed ${installed:-unknown}) but libnvidia-ml.so.$kernel is on disk and the agent auto-discovery will use it"
  else
    note="driver/library mismatch (kernel $kernel, installed ${installed:-unknown}) and no userspace library matches the loaded module: GPU metrics need a reboot or a matching driver package; agent monitoring is unaffected"
  fi
  echo "gpu: $note"
  journal_note "gpu: $note"
  return 0
}

# A single is-active read is not evidence: during a restart loop systemd
# reports 'activating' at some instants and 'active' at others. Require an
# active unit with a numeric, nonzero, unchanged MainPID and zero restarts
# across several samples. The sample count and gap are overridable only so a
# fixture harness can run the same code in milliseconds; both are pinned to
# safe real-world values by default.
service_stable() {
  local label="$1" samples="${EBBTOP_STABILITY_SAMPLES:-4}"
  local gap="${EBBTOP_STABILITY_GAP:-2}" i state pid restarts
  [[ "$samples" =~ ^[0-9]+$ ]] && (( samples >= 2 )) || samples=4
  [[ "$gap" =~ ^[0-9]+$ ]] || gap=2
  STABLE_PID="" STABLE_RESTARTS=""
  for ((i = 0; i < samples; i++)); do
    state="$(systemctl --user is-active "$SERVICE_UNIT" 2>/dev/null || true)"
    pid="$(systemctl --user show -p MainPID --value "$SERVICE_UNIT" 2>/dev/null || true)"
    restarts="$(systemctl --user show -p NRestarts --value "$SERVICE_UNIT" 2>/dev/null || true)"
    if [[ "$state" != active ]]; then
      echo "stability: $label is-active=${state:-unknown}" >&2; return 1
    fi
    if [[ ! "$pid" =~ ^[0-9]+$ ]] || (( pid == 0 )); then
      echo "stability: $label MainPID=${pid:-unknown}" >&2; return 1
    fi
    if [[ ! "$restarts" =~ ^[0-9]+$ ]] || (( restarts != 0 )); then
      echo "stability: $label NRestarts=${restarts:-unknown}" >&2; return 1
    fi
    if [[ -n "$STABLE_PID" ]] && [[ "$pid" != "$STABLE_PID" ]]; then
      echo "stability: $label MainPID changed $STABLE_PID -> $pid" >&2; return 1
    fi
    STABLE_PID="$pid" STABLE_RESTARTS="$restarts"
    if (( i + 1 < samples )); then sleep "$gap"; fi
  done
  printf 'stable: %s MainPID=%s NRestarts=%s across %s samples\n' \
    "$label" "$STABLE_PID" "$STABLE_RESTARTS" "$samples"
}

# Stage the package binary and prove it is the version the BUILD claims and
# that an authenticated loopback probe succeeds. Nothing on the host is
# swapped until this returns 0.
probe_candidate_binary() {
  local cand="$1" pkg="$2" tmp="$3" expected actual port pid rc=1 i tok
  expected="$(sed -n 's/^version=//p' "$pkg/BUILD" | head -n 1)"
  [[ -n "$expected" ]] || { echo "candidate: BUILD has no version= line" >&2; return 1; }
  actual="$("$cand" --version 2>/dev/null || true)"
  if [[ "$actual" != "ebbtop-agent $expected" ]]; then
    echo "candidate: --version '$actual' does not match packaged BUILD '$expected'" >&2
    journal_note "agent update refused: candidate version '$actual' does not match BUILD '$expected'"
    return 1
  fi
  port="${EBBTOP_PROBE_PORT:-45979}"
  tok="$(head -c 32 /dev/urandom | od -An -tx1 | tr -d ' \n')"
  ( umask 077
    printf 'EBBTOP_BIND=127.0.0.1\nEBBTOP_TOKEN=%s\n' "$tok" > "$tmp/probe.env"
    printf '%s\n' "$tok" > "$tmp/ebbtop.token" )
  mkdir -p "$tmp/state"
  echo "candidate: version $expected, probing 127.0.0.1:$port"
  EBBTOP_STATE_DIR="$tmp/state" "$cand" --bind 127.0.0.1 --port "$port" \
    > "$tmp/candidate.log" 2>&1 &
  pid=$!
  for ((i = 0; i < 25; i++)); do
    if "$cand" --probe "127.0.0.1:$port" --token-file "$tmp/ebbtop.token" \
        --timeout-ms 400 > "$tmp/probe.log" 2>&1; then
      rc=0; break
    fi
    kill -0 "$pid" 2>/dev/null || break
    sleep 0.2
  done
  kill "$pid" 2>/dev/null || true
  wait "$pid" 2>/dev/null || true
  if (( rc != 0 )); then
    echo "candidate: loopback probe failed: $(cat "$tmp/probe.log" 2>/dev/null || echo 'no detail')" >&2
    journal_note "agent update refused: the staged candidate failed its loopback probe"
    return 1
  fi
  echo "probe: candidate binary ok on 127.0.0.1:$port"
}

# Start the packaged unit under a temporary name, with the staged candidate
# binary and an isolated loopback environment. If this host refuses any
# hardening directive, the candidate never reaches a stable MainPID and the
# live service is never touched.
probe_candidate_unit() {
  local pkg="$1" tmp="$2" probe_unit="$HOME/.config/systemd/user/ebbtop-agent-candidate.service"
  local rc=0
  sed -e "s|^EnvironmentFile=.*|EnvironmentFile=$tmp/probe.env|" \
      -e "s|^ExecStart=.*|ExecStart=$SVC/bin/ebbtop-agent.new --bind 127.0.0.1 --port ${EBBTOP_PROBE_PORT:-45979}|" \
      "$pkg/ebbtop-agent.service" > "$probe_unit"
  chmod 644 "$probe_unit"
  SERVICE_UNIT="ebbtop-agent-candidate.service"
  systemctl --user daemon-reload 2>/dev/null || true
  if ! systemctl --user start "$SERVICE_UNIT" >/dev/null 2>&1; then rc=1; fi
  if (( rc == 0 )) && ! service_stable "candidate unit" 3 1; then rc=1; fi
  systemctl --user stop "$SERVICE_UNIT" >/dev/null 2>&1 || true
  systemctl --user daemon-reload 2>/dev/null || true
  rm -f -- "$probe_unit"
  SERVICE_UNIT="ebbtop-agent.service"
  systemctl --user daemon-reload 2>/dev/null || true
  if (( rc != 0 )); then
    echo "candidate: unit refused or unstable on this host; keeping the working unit" >&2
    journal_note "agent update: packaged unit refused or unstable on this host; previous unit kept"
    return 1
  fi
  echo "probe: candidate unit started with a stable MainPID"
}

# A unit that cannot be started even after the capability-related directives
# are dropped: fall back to the functional core of the unit.
write_fallback_unit() {
  local pkg="$1" reason="$2"
  if [[ -f "$UNIT" ]]; then
    printf '%s\n' "$(date -u +%FT%TZ) $reason" > "$SVC/unit-fallback"
    echo "unit: kept previous unit ($reason)"
    return 0
  fi
  grep -vE '^(CapabilityBoundingSet|ProtectClock|ProtectHostname|MemoryDenyWriteExecute|RestrictSUIDSGID|RestrictRealtime)=' \
    "$pkg/ebbtop-agent.service" > "$UNIT"
  printf '%s\n' "$(date -u +%FT%TZ) $reason" > "$SVC/unit-fallback"
  echo "unit: installed minimal fallback unit ($reason)"
}

# Restore the previous binary and unit and restart the service. Returns 0 only
# when the previous bytes are back, the previous unit (when the host had one)
# is back, and the restarted service is active on a stable MainPID. Only a 0
# here lets the caller report result=restored; anything else is result=failed.
restore_previous() {
  local why="$1" want_sha="$2" had_unit="$3" restored="" state="" ok=1
  echo "upgrade failed: $why" >&2
  journal_note "agent update failed: $why"
  if [[ -f "$SVC/bin/ebbtop-agent.bak" ]]; then
    if mv -f "$SVC/bin/ebbtop-agent.bak" "$SVC/bin/ebbtop-agent"; then
      restored="$(sha256sum "$SVC/bin/ebbtop-agent" | cut -d' ' -f1)"
      echo "restored: previous binary ${restored:0:16}"
    else
      ok=0
    fi
  else
    ok=0
  fi
  if [[ -n "$want_sha" && "$restored" != "$want_sha" ]]; then ok=0; fi
  if [[ -f "$UNIT.bak" ]]; then
    cp -f -- "$UNIT.bak" "$UNIT" || ok=0
    echo "restored: previous unit"
  elif (( had_unit == 1 )); then
    # The host had a unit before the swap and none could be put back.
    ok=0
  fi
  systemctl --user daemon-reload 2>/dev/null || true
  systemctl --user reset-failed "$SERVICE_UNIT" >/dev/null 2>&1 || true
  systemctl --user restart "$SERVICE_UNIT" >/dev/null 2>&1 || ok=0
  if ! service_stable "restored service" 2 1; then
    ok=0
    state="$(systemctl --user is-active "$SERVICE_UNIT" 2>/dev/null || true)"
    echo "restore could not be verified (is-active: ${state:-unknown})"
  elif (( ok == 0 )); then
    echo "restore could not be verified (the binary or unit is not the previous one)" >&2
  fi
  if (( ok )); then
    echo "install failed; the previous version is running again"
    journal_note "agent update: the previous binary and unit are back"
  fi
  journal_hint
  (( ok ))
}

# Every post-swap step funnels its failure here: restore the previous release,
# then print exactly one result line. Returns 1 so the caller propagates.
swap_failed() {
  SWAP_RESTORING=1
  if restore_previous "$1" "$SWAP_PREV_SHA" "$SWAP_HAD_UNIT"; then
    emit_result "result=restored version=${SWAP_PREV_VER:-unknown}"
  else
    echo "the previous version could not be restored and verified" >&2
    emit_result "result=failed reason=restore-not-verified"
  fi
  if [[ -n "$UPDATE_TMP" && -d "$UPDATE_TMP" ]]; then rm -rf -- "$UPDATE_TMP"; UPDATE_TMP=""; fi
  return 1
}

# A weekly, read-only reminder in the journal. It never installs, restarts or
# upgrades anything: the operator still has to run the named --update command.
# The release version can be injected for fixture runs; in production it comes
# from the same GitHub Releases endpoint the desktop updater uses.
# Every step here must run under errexit: the caller executes this helper in a
# plain `( set -e; install_update_reminder )` subshell, so the first failed
# write, chmod, daemon-reload or enable aborts it (nonzero) before the installed
# line, and the caller reports the reminder as not installed. Do not call this
# helper from a `||` list, `if` condition or other condition context: bash
# disables errexit for the whole body there, which is the round-2 defect.
install_update_reminder() {
  local script="$SVC/bin/agent-update-reminder.sh"
  local unit="$HOME/.config/systemd/user/ebbtop-agent-update-reminder.service"
  local timer="$HOME/.config/systemd/user/ebbtop-agent-update-reminder.timer"
  cat > "$script" <<'REMINDER'
#!/usr/bin/env bash
# Weekly EbbTop agent upgrade reminder. Read-only: never upgrades the agent.
set -u
SVC="$HOME/services/ebbtop-agent"
BIN="$SVC/bin/ebbtop-agent"
command -v logger >/dev/null 2>&1 || exit 0
[[ -x "$BIN" ]] || exit 0
agent="$("$BIN" --version 2>/dev/null | awk '{print $NF}')"
[[ -n "$agent" ]] || exit 0
latest="${EBBTOP_RELEASE_VERSION:-}"
if [[ -z "$latest" ]]; then
  command -v curl >/dev/null 2>&1 || exit 0
  latest="$(curl -fsSL --max-time 10 https://api.github.com/repos/Ebbwater/ebbtop/releases/latest 2>/dev/null \
    | sed -n 's/.*"tag_name"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/p' | head -n 1 | sed 's/^v//')"
fi
[[ -n "$latest" ]] || exit 0
older() {
  local -a a=() b=() i
  IFS=. read -r -a a <<< "$1"
  IFS=. read -r -a b <<< "$2"
  for ((i = 0; i < ${#a[@]} || i < ${#b[@]}; i++)); do
    local x="${a[i]:-0}" y="${b[i]:-0}"
    x="${x//[!0-9]/}"; y="${y//[!0-9]/}"
    x="${x:-0}"; y="${y:-0}"
    (( 10#$x < 10#$y )) && return 0
    (( 10#$x > 10#$y )) && return 1
  done
  return 1
}
if older "$agent" "$latest"; then
  logger -t ebbtop-agent-update "agent $agent is behind release $latest; upgrade this host with: curl -fsSL https://github.com/Ebbwater/ebbtop/releases/latest/download/ebbtop-install.sh | bash -s -- --update"
fi
exit 0
REMINDER
  chmod 755 "$script"
  cat > "$unit" <<'UNIT'
[Unit]
Description=EbbTop agent upgrade reminder (read-only)

[Service]
Type=oneshot
ExecStart=%h/services/ebbtop-agent/bin/agent-update-reminder.sh
UNIT
  cat > "$timer" <<'TIMER'
[Unit]
Description=Weekly EbbTop agent upgrade reminder

[Timer]
OnCalendar=weekly
Persistent=true

[Install]
WantedBy=timers.target
TIMER
  chmod 644 "$unit" "$timer"
  systemctl --user daemon-reload
  # `enable --now`, not plain `enable`: enabling only links the unit into
  # timers.target.wants, so on a host whose user manager is already running the
  # timer stays loaded and enabled but inactive with no next elapse, and the
  # reminder never fires until the next login. --now starts it and arms the
  # calendar in the same step. Measured on a host where timers.target was active
  # with other timers scheduled: ActiveState=inactive, NextElapseUSecRealtime empty.
  # Nothing here is best-effort: with errexit on (the caller runs this helper in
  # its own errexit shell), a failed write, reload or enable aborts the helper
  # before the installed line below, so the operator never sees a false claim.
  systemctl --user enable --now ebbtop-agent-update-reminder.timer >/dev/null
  echo "reminder: weekly journal reminder installed and armed (read-only, no automatic upgrade)"
  return 0
}

# Pairing (P3a) is an opt-in surface of the installed binary. Capability is read
# from the installed bytes rather than probed by running the agent: a binary
# from before pairing does not handle --help either, it ignores the unknown flag
# and starts serving, so a --help probe is not inert. The binary that implements
# `--pair` carries that literal as its argument name.
supports_pairing() {
  LC_ALL=C grep -qaF -e '--pair' "$1" 2>/dev/null
}

install_prebuilt() {
  local dir="$SCRIPT_DIR" arch addr holder prev_sha="" state running restored
  local listen linger tok

  # Refuse anything we cannot install on this host before touching the service.
  arch="$(uname -m)"
  [[ "$arch" == "x86_64" ]] \
    || die "unsupported architecture '$arch': this package is x86_64 only"
  verify_package "$dir"
  addr="$(prebuilt_bind)" || exit 1

  migrate_from_kmon

  # Port must be free or already ours.
  holder="$(ss -tlnpH "sport = :$PORT" 2>/dev/null || true)"
  if [[ -n "$holder" && "$holder" != *ebbtop-agent* ]]; then
    echo "port $PORT held by something else: $holder"; exit 1
  fi

  mkdir -p "$SVC/bin" "$(dirname "$UNIT")"
  if [[ -f "$SVC/bin/ebbtop-agent" ]]; then
    cp -p "$SVC/bin/ebbtop-agent" "$SVC/bin/ebbtop-agent.bak"
    prev_sha="$(sha256sum "$SVC/bin/ebbtop-agent" | cut -d' ' -f1)"
  fi
  install -m 755 "$dir/ebbtop-agent" "$SVC/bin/ebbtop-agent"

  # An existing agent.env is never rewritten: bind address, token and any
  # settings the operator appended after first install stay byte-identical.
  if [[ ! -f "$SVC/agent.env" ]]; then
    ( umask 077
      tok="$(head -c 32 /dev/urandom | od -An -tx1 | tr -d ' \n')"
      printf 'EBBTOP_BIND=%s\nEBBTOP_AGENT_PROCESSES_TTL_MS=500\nEBBTOP_AGENT_METRICS_TTL_MS=100\nEBBTOP_STATE_DIR=%s\nEBBTOP_TOKEN=%s\n' "$addr" "$SVC" "$tok" > "$SVC/agent.env"
      printf '%s\n' "$tok" > "$SVC/ebbtop.token"
      echo "new token written to $SVC/ebbtop.token (mode 600)" )
    chmod 600 "$SVC/agent.env" "$SVC/ebbtop.token"
  fi

  # Keep the previous unit as well as the previous binary: a unit whose
  # hardening is refused by this host must not survive a failed install.
  if [[ -f "$UNIT" ]]; then cp -p -- "$UNIT" "$UNIT.bak"; fi
  install -m 644 "$dir/ebbtop-agent.service" "$UNIT"
  systemctl --user daemon-reload
  systemctl --user enable ebbtop-agent.service
  systemctl --user restart ebbtop-agent.service
  sleep 2

  state="$(systemctl --user is-active ebbtop-agent.service || true)"
  if [[ "$state" != "active" ]]; then
    echo "ebbtop-agent failed to start after install (is-active: ${state:-unknown})"
    if [[ -n "$prev_sha" ]]; then
      mv -f "$SVC/bin/ebbtop-agent.bak" "$SVC/bin/ebbtop-agent"
      if [[ -f "$UNIT.bak" ]]; then cp -f -- "$UNIT.bak" "$UNIT"; fi
      systemctl --user restart ebbtop-agent.service
      sleep 2
      restored="$(sha256sum "$SVC/bin/ebbtop-agent" | cut -d' ' -f1)"
      state="$(systemctl --user is-active ebbtop-agent.service || true)"
      running="$(systemctl --user show -p ExecStart --value ebbtop-agent.service | grep -o 'path=[^ ;]*' | cut -d= -f2)"
      [[ "$restored" == "$prev_sha" ]] \
        || echo "restored binary sha256 $restored does not match the previous $prev_sha"
      [[ "$running" == "$SVC/bin/ebbtop-agent" ]] \
        || echo "unit ExecStart path '$running' is not the restored binary"
      if [[ "$restored" == "$prev_sha" && "$running" == "$SVC/bin/ebbtop-agent" && "$state" == "active" ]]; then
        echo "restored previous binary: ${prev_sha:0:16} ($SVC/bin/ebbtop-agent)"
        echo "install failed; the previous version is running again"
      else
        echo "restore could not be verified (is-active: ${state:-unknown})"
      fi
      exit 1
    fi
    echo "fresh install failed to start; no previous binary to restore"
    exit 1
  fi

  echo "version: $(sed -n 's/^version=//p' "$dir/BUILD")"
  echo "active: $state"
  listen="$(ss -tlnH "sport = :$PORT" | awk '{print $4}' | paste -sd' ')"
  echo "listen: ${listen:-none (nothing listening on port $PORT)}"
  echo "binary: $(sha256sum "$SVC/bin/ebbtop-agent" | cut -c1-16)"
  echo "loaded: $(systemctl --user show -p ExecStart --value ebbtop-agent.service | grep -o 'path=[^ ;]*')"
  linger=""
  if command -v loginctl >/dev/null 2>&1; then
    linger="$(loginctl show-user "$(id -un)" -p Linger --value 2>/dev/null || true)"
  fi
  if [[ "$linger" == "yes" ]]; then
    echo "linger: yes (unit starts at boot)"
  else
    echo "linger: ${linger:-unknown} - this unit will NOT start at boot; enable it with: sudo loginctl enable-linger $(id -un)"
  fi
  gpu_note

  # P3a: one hint line, and only when the installed binary can mint a code.
  # The installer never mints a code and never prints a code or token value;
  # `--pair` prints the code itself, on this host's terminal.
  if supports_pairing "$SVC/bin/ebbtop-agent"; then
    echo "pair: mint a pairing code on this host with: $SVC/bin/ebbtop-agent --pair"
  fi
}

# The named, idempotent upgrade path. It stages the package binary, checks its
# version, probes it on loopback, probes the unit under a temporary name, and
# only then swaps. Every step after the swap runs under swap_failed, so no
# failure can exit with the candidate half-installed, and the run always ends
# with exactly one result= line on stdout.
install_prebuilt_update() {
  local dir="$SCRIPT_DIR" tmp prev_sha="" prev_ver="" cand_sha="" ver state listen linger
  local unit_ok=1 addr="" bind="" tok=""
  UPDATE_STARTED=1
  tmp="$(mktemp -d "${TMPDIR:-/tmp}/ebbtop-update.XXXXXXXX")" || die "cannot create a staging directory"
  UPDATE_TMP="$tmp"

  verify_package "$dir" || { UPDATE_TMP=""; rm -rf -- "$tmp"; return 1; }
  addr="$(prebuilt_bind)" || { UPDATE_TMP=""; rm -rf -- "$tmp"; return 1; }
  migrate_from_kmon

  holder="$(ss -tlnpH "sport = :$PORT" 2>/dev/null || true)"
  if [[ -n "$holder" && "$holder" != *ebbtop-agent* ]]; then
    echo "port $PORT held by something else: $holder" >&2
    UPDATE_TMP=""; rm -rf -- "$tmp"; return 1
  fi

  mkdir -p "$SVC/bin" "$(dirname "$UNIT")"
  ver="$(sed -n 's/^version=//p' "$dir/BUILD" | head -n 1)"
  cand_sha="$(sha256sum "$dir/ebbtop-agent" | cut -d' ' -f1)"

  # Idempotence: the verified candidate is already the installed binary and
  # the unit is either the packaged one or a recorded fallback. Prove the
  # service is healthy and change nothing. The host is at this version, so the
  # result line says installed; only the result line is new on this path.
  if [[ -f "$SVC/bin/ebbtop-agent" ]]; then
    prev_sha="$(sha256sum "$SVC/bin/ebbtop-agent" | cut -d' ' -f1)"
    # Read before anything is staged or swapped: this is the release a failed
    # swap has to name when it restores.
    prev_ver="$(installed_version "$SVC/bin/ebbtop-agent")"
    if [[ "$prev_sha" == "$cand_sha" ]] \
       && { cmp -s "$dir/ebbtop-agent.service" "$UNIT" || [[ -f "$SVC/unit-fallback" ]]; }; then
      if service_stable "installed service" 3 1; then
        echo "already at version ${ver:-unknown}; nothing to update"
        echo "active: active"
        echo "listen: $(ss -tlnH "sport = :$PORT" | awk '{print $4}' | paste -sd' ' || true)"
        echo "binary: ${prev_sha:0:16}"
        # Name a recorded fallback the same way a fresh probe does, so the
        # wrapper does not read a kept working unit as a failed verification.
        if [[ -f "$SVC/unit-fallback" ]]; then
          echo "unit: kept previous unit (hardening refused on this host)"
        else
          echo "unit: unchanged"
        fi
        UPDATE_TMP=""; rm -rf -- "$tmp"
        emit_result "result=installed version=${ver:-unknown}"
        return 0
      fi
      echo "installed binary is at version $ver but the service is not stable; re-staging"
    fi
  fi

  # Stage under a separate name. The live binary is untouched until the
  # candidate has proved both its version and its probe.
  install -m 755 "$dir/ebbtop-agent" "$SVC/bin/ebbtop-agent.new"
  if ! probe_candidate_binary "$SVC/bin/ebbtop-agent.new" "$dir" "$tmp"; then
    rm -f -- "$SVC/bin/ebbtop-agent.new"; UPDATE_TMP=""; rm -rf -- "$tmp"
    return 1
  fi
  probe_candidate_unit "$dir" "$tmp" || unit_ok=0

  if [[ -f "$SVC/bin/ebbtop-agent" ]]; then
    prev_sha="$(sha256sum "$SVC/bin/ebbtop-agent" | cut -d' ' -f1)"
    prev_ver="$(installed_version "$SVC/bin/ebbtop-agent")"
    cp -p "$SVC/bin/ebbtop-agent" "$SVC/bin/ebbtop-agent.bak"
  fi
  if [[ -f "$UNIT" ]]; then SWAP_HAD_UNIT=1; cp -p -- "$UNIT" "$UNIT.bak"; fi
  SWAP_PREV_SHA="$prev_sha"
  SWAP_PREV_VER="$prev_ver"

  # --- the swap ------------------------------------------------------------
  # From here the host carries the candidate binary. Every step below is
  # guarded by swap_failed, which puts the previous binary and unit back,
  # restarts them and verifies the result before the run reports it.
  SWAPPED=1
  install -m 755 "$SVC/bin/ebbtop-agent.new" "$SVC/bin/ebbtop-agent" \
    || { swap_failed "the candidate binary could not be installed"; return 1; }
  rm -f -- "$SVC/bin/ebbtop-agent.new" \
    || { swap_failed "the staged candidate could not be removed"; return 1; }

  if (( unit_ok )); then
    rm -f -- "$SVC/unit-fallback"
    install -m 644 "$dir/ebbtop-agent.service" "$UNIT" \
      || { swap_failed "the packaged unit could not be installed"; return 1; }
    echo "unit: packaged unit"
  else
    write_fallback_unit "$dir" "hardening refused by this host" \
      || { swap_failed "the fallback unit could not be written"; return 1; }
  fi

  # agent.env is never rewritten: bind address, token and operator settings
  # survive the update byte-identically.
  if [[ ! -f "$SVC/agent.env" ]]; then
    if ! ( umask 077
      tok="$(head -c 32 /dev/urandom | od -An -tx1 | tr -d ' \n')" &&
      printf 'EBBTOP_BIND=%s\nEBBTOP_AGENT_PROCESSES_TTL_MS=500\nEBBTOP_AGENT_METRICS_TTL_MS=100\nEBBTOP_STATE_DIR=%s\nEBBTOP_TOKEN=%s\n' "$addr" "$SVC" "$tok" > "$SVC/agent.env" &&
      printf '%s\n' "$tok" > "$SVC/ebbtop.token" ); then
      swap_failed "the token and agent.env could not be written"; return 1
    fi
    chmod 600 "$SVC/agent.env" "$SVC/ebbtop.token" \
      || { swap_failed "the token and agent.env could not be protected"; return 1; }
  fi

  systemctl --user daemon-reload \
    || { swap_failed "daemon-reload failed after the swap"; return 1; }
  # reset-failed only clears a previous failure; it cannot fail the upgrade.
  systemctl --user reset-failed "$SERVICE_UNIT" >/dev/null 2>&1 || true
  systemctl --user restart "$SERVICE_UNIT" \
    || { swap_failed "the service failed to restart after the swap"; return 1; }
  if ! service_stable "installed service" 4 2; then
    swap_failed "service did not reach a stable MainPID after the swap"; return 1
  fi

  # An authenticated probe against the service we just started, using the
  # existing token file and the configured bind address.
  if [[ -f "$SVC/ebbtop.token" ]]; then
    bind="$(prebuilt_bind)" \
      || { swap_failed "the configured bind address could not be read after the swap"; return 1; }
    if ! "$SVC/bin/ebbtop-agent" --probe "$bind:$PORT" \
          --token-file "$SVC/ebbtop.token" --timeout-ms 2000 > "$tmp/live-probe.log" 2>&1; then
      cat "$tmp/live-probe.log" >&2 || true
      swap_failed "authenticated probe of the running service failed"; return 1
    fi
    echo "probe: live service ok at $bind:$PORT"
  fi

  # The weekly reminder is ancillary: a host that cannot take the timer still
  # gets the new agent, so its failure must not roll the swap back. It must not
  # be swallowed either. The helper runs in its own shell with errexit on, so
  # the first failed write aborts it; it is called as a plain command, never in
  # a `||` list or other condition context (that context is what suppressed
  # errexit inside it in the round-2 defect). The status is read from $? and
  # turned into one warning; the agent is reported installed either way.
  local reminder_rc=0
  set +e
  ( set -e; install_update_reminder )
  reminder_rc=$?
  set -e
  if (( reminder_rc != 0 )); then
    echo "warning: weekly journal reminder NOT installed (the agent itself is installed); see the error above for the failed write, then re-run --update" >&2
    journal_note "agent update: the weekly reminder was not installed; the agent itself is installed"
  fi

  state="$(systemctl --user is-active "$SERVICE_UNIT" 2>/dev/null || true)"
  listen="$(ss -tlnH "sport = :$PORT" | awk '{print $4}' | paste -sd' ' || true)"
  linger=""
  if command -v loginctl >/dev/null 2>&1; then
    linger="$(loginctl show-user "$(id -un)" -p Linger --value 2>/dev/null || true)"
  fi
  echo "version: ${ver:-unknown}"
  echo "active: ${state:-unknown}"
  echo "listen: ${listen:-none (nothing listening on port $PORT)}"
  echo "binary: $(sha256sum "$SVC/bin/ebbtop-agent" | cut -c1-16)"
  echo "loaded: $(systemctl --user show -p ExecStart --value "$SERVICE_UNIT" | grep -o 'path=[^ ;]*' | cut -d= -f2)"
  if [[ "${linger:-}" == yes ]]; then echo "linger: yes (unit starts at boot)"; fi
  gpu_note
  if supports_pairing "$SVC/bin/ebbtop-agent"; then
    echo "pair: mint a pairing code on this host with: $SVC/bin/ebbtop-agent --pair"
  fi
  UPDATE_TMP=""; rm -rf -- "$tmp"
  emit_result "result=installed version=${ver:-unknown}"
}

# --- uninstall -------------------------------------------------------------
# Token files and pairing state are counted, never read out. Without --purge
# they stay where they are: the next install reuses the token and the clients
# already enrolled. With --purge the service directory is removed, and the
# pairing state is removed from the resolved state directory (pairing_dir)
# when that points elsewhere (the agent's `--pair` and `/pair` share it).
token_files() {
  local f
  for f in "$SVC/ebbtop.token" "$SVC/kmon.token"; do
    if [[ -f "$f" ]]; then printf '%s\n' "$f"; fi
  done
}

# Resolved pairing-state directory, in precedence order: this process's
# EBBTOP_STATE_DIR, then the last plain EBBTOP_STATE_DIR assignment in
# agent.env (the pin a fresh install writes; systemd applies the last one),
# then $SVC. The file is read line by line and never sourced or eval'd;
# quoted or backslash-escaped values are not plain assignments and are
# ignored, as an empty value is (the agent treats it as unset).
pairing_dir() {
  local dir="" line key value
  if [[ -n "${EBBTOP_STATE_DIR:-}" ]]; then
    printf '%s\n' "$EBBTOP_STATE_DIR"
    return 0
  fi
  if [[ -f "$SVC/agent.env" ]]; then
    while IFS= read -r line || [[ -n "$line" ]]; do
      line="${line%$'\r'}"
      line="${line#"${line%%[![:blank:]]*}"}"
      [[ -z "$line" ]] && continue
      case "$line" in '#'*) continue ;; ';'*) continue ;; esac
      [[ "$line" == *=* ]] || continue
      key="${line%%=*}"
      key="${key%"${key##*[![:blank:]]}"}"
      [[ "$key" == EBBTOP_STATE_DIR ]] || continue
      value="${line#*=}"
      value="${value#"${value%%[![:blank:]]*}"}"
      value="${value%"${value##*[![:blank:]]}"}"
      case "$value" in ''|*\"*|*\'*|*\\*) continue ;; esac
      dir="$value"
    done < "$SVC/agent.env"
  fi
  printf '%s\n' "${dir:-$SVC}"
}

pairing_files() {
  local dir="${1:-}" f
  if [[ -z "$dir" ]]; then dir="$(pairing_dir)"; fi
  for f in pairing.json clients.json; do
    if [[ -f "$dir/$f" ]]; then printf '%s\n' "$dir/$f"; fi
  done
}

uninstall_agent() {
  local purge="$1" st en listen pdir
  local -a toks=() pairs=()

  pdir="$(pairing_dir)"
  mapfile -t toks < <(token_files)
  mapfile -t pairs < <(pairing_files "$pdir")

  if [[ ! -e "$UNIT" && ! -e "$OLD_UNIT" && ! -e "$SVC/bin/ebbtop-agent" && ${#toks[@]} -eq 0 && ${#pairs[@]} -eq 0 ]]; then
    echo "nothing to remove on this host (no $UNIT, no $OLD_UNIT, no $SVC/bin/ebbtop-agent, no token or pairing state)"
    return 0
  fi

  echo "unit: $UNIT"
  echo "binary: $SVC/bin/ebbtop-agent"
  echo "tokens: ${#toks[@]} file(s) present"
  echo "pairing: ${#pairs[@]} state file(s) present"
  if (( purge )); then
    echo "plan: stop and disable the unit, remove the unit file and the binary, then delete $SVC and the pairing state (the token goes with it; clients lose access)"
    if [[ "$pdir" != "$SVC" ]]; then
      echo "plan: pairing state resolved in $pdir: only pairing.json/clients.json are deleted there"
    fi
  else
    echo "plan: stop and disable the unit, remove the unit file and the binary; keep $SVC (token, settings and pairing state)"
    if [[ "$pdir" != "$SVC" ]]; then
      echo "plan: pairing state in $pdir is also kept"
    fi
  fi

  systemctl --user stop ebbtop-agent.service 2>/dev/null || true
  systemctl --user disable ebbtop-agent.service 2>/dev/null || true
  rm -f -- "$UNIT" "$OLD_UNIT"
  systemctl --user daemon-reload 2>/dev/null || true
  rm -f -- "$SVC/bin/ebbtop-agent" "$SVC/bin/ebbtop-agent.bak"
  if (( purge )); then
    if (( ${#pairs[@]} )); then rm -f -- "${pairs[@]}"; fi
    rm -rf -- "$SVC"
  fi

  st="$(systemctl --user is-active ebbtop-agent.service 2>/dev/null || true)"
  en="$(systemctl --user is-enabled ebbtop-agent.service 2>/dev/null || true)"
  listen="$(ss -tlnH "sport = :$PORT" 2>/dev/null | awk '{print $4}' | paste -sd' ' || true)"
  echo "unit: ${st:-unknown} (${en:-not-found})"
  if [[ -e "$UNIT" ]]; then echo "unit file: still present at $UNIT"; else echo "unit file: removed"; fi
  if [[ -e "$SVC/bin/ebbtop-agent" ]]; then echo "binary: still present at $SVC/bin/ebbtop-agent"; else echo "binary: removed"; fi
  echo "listen: ${listen:-none (nothing listening on port $PORT)}"
  if (( purge )); then
    echo "tokens: ${#toks[@]} file(s) deleted"
    echo "pairing: ${#pairs[@]} state file(s) deleted"
    if [[ -e "$SVC" ]]; then echo "state: $SVC still exists"; else echo "state: $SVC removed"; fi
  else
    echo "tokens: ${#toks[@]} file(s) kept in $SVC (--purge deletes them)"
    echo "pairing: ${#pairs[@]} state file(s) kept (--purge deletes them)"
  fi
}

# --- dispatch --------------------------------------------------------------
MODE=""
PURGE=0
set_mode() {
  local want="$1"
  if [[ -n "$MODE" && "$MODE" != "$want" ]]; then
    # --prebuilt --update and --update --prebuilt name the same operation.
    if [[ "$MODE" == prebuilt && "$want" == update ]] \
       || [[ "$MODE" == update && "$want" == prebuilt ]]; then
      return 0
    fi
    echo "conflicting modes: $MODE and $want" >&2; usage; exit 2
  fi
  MODE="$want"
}
for arg in "$@"; do
  case "$arg" in
    --prebuilt)  set_mode prebuilt ;;
    --update)    UPDATE_MODE=1; set_mode update ;;
    --rollback)  set_mode rollback ;;
    --uninstall) set_mode uninstall ;;
    --purge)     PURGE=1 ;;
    *)           echo "unknown option: $arg" >&2; usage; exit 2 ;;
  esac
done
[[ -z "$MODE" ]] && MODE=source
if (( PURGE )) && [[ "$MODE" != uninstall ]]; then
  echo "--purge only makes sense with --uninstall" >&2; usage; exit 2
fi
if (( UPDATE_MODE )) && [[ "$MODE" != update && "$MODE" != prebuilt ]]; then
  echo "--update only makes sense with a packaged install" >&2; usage; exit 2
fi

if [[ "$MODE" == "rollback" ]]; then
  if [[ -f "$SVC/bin/ebbtop-agent.bak" ]]; then
    mv "$SVC/bin/ebbtop-agent.bak" "$SVC/bin/ebbtop-agent"
  else
    echo "no .bak to roll back to"
    exit 1
  fi
  systemctl --user restart ebbtop-agent.service
  echo "rolled back"; exit 0
fi

if [[ "$MODE" == "uninstall" ]]; then
  uninstall_agent "$PURGE"
  exit 0
fi

if [[ "$MODE" == "prebuilt" || "$MODE" == "update" ]]; then
  if (( UPDATE_MODE )); then install_prebuilt_update; else install_prebuilt; fi
  exit 0
fi

migrate_from_kmon

# Port must be free or already ours.
holder="$(ss -tlnpH "sport = :$PORT" 2>/dev/null || true)"
if [[ -n "$holder" && "$holder" != *ebbtop-agent* ]]; then
  echo "port $PORT held by something else: $holder"; exit 1
fi

# GPU on: gfxinfo is built without its AMD/libdrm path (needs libdrm headers
# the build host may lack); NVIDIA plus the NVML fallback cover that host.
(cd "$REPO" && cargo build --release --locked -p ebbtop-agent --no-default-features --features gpu,podman-db)

mkdir -p "$SVC/bin" "$(dirname "$UNIT")"
[[ -f "$SVC/bin/ebbtop-agent" ]] && cp -p "$SVC/bin/ebbtop-agent" "$SVC/bin/ebbtop-agent.bak"
install -m 755 "$BIN" "$SVC/bin/ebbtop-agent"

( umask 077
  if [[ ! -f "$SVC/agent.env" ]]; then
    [[ -n "$ADDR" ]] || { echo "fresh install needs EBBTOP_ADDR=this host's tailnet/LAN IP"; exit 1; }
    tok="$(head -c 32 /dev/urandom | od -An -tx1 | tr -d ' \n')"
    printf 'EBBTOP_BIND=%s\nEBBTOP_AGENT_PROCESSES_TTL_MS=500\nEBBTOP_AGENT_METRICS_TTL_MS=100\nEBBTOP_STATE_DIR=%s\nEBBTOP_TOKEN=%s\n' "$ADDR" "$SVC" "$tok" > "$SVC/agent.env"
    printf '%s\n' "$tok" > "$SVC/ebbtop.token"
    echo "new token written to $SVC/ebbtop.token (mode 600)"
  fi )
chmod 600 "$SVC/agent.env" "$SVC/ebbtop.token" 2>/dev/null || true
# Settings added after first install; appended once, token untouched.
grep -q '^EBBTOP_AGENT_METRICS_TTL_MS=' "$SVC/agent.env" || echo 'EBBTOP_AGENT_METRICS_TTL_MS=100' >> "$SVC/agent.env"

install -m 644 "$REPO/deploy/ebbtop-agent.service" "$UNIT"
systemctl --user daemon-reload
systemctl --user enable ebbtop-agent.service
systemctl --user restart ebbtop-agent.service
sleep 2

echo "active: $(systemctl --user is-active ebbtop-agent.service)"
echo "listen: $(ss -tlnH "sport = :$PORT" | awk '{print $4}' | paste -sd' ')"
echo "binary: $(sha256sum "$SVC/bin/ebbtop-agent" | cut -c1-16)"
echo "loaded: $(systemctl --user show -p ExecStart --value ebbtop-agent.service | grep -o 'path=[^ ;]*')"
gpu_note
