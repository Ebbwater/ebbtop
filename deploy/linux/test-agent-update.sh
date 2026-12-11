#!/usr/bin/env bash
# Issue 17: exercise the named, safe agent upgrade path with a stubbed
# systemd user manager, socket table and logger. No real service, listener or
# home directory is touched. One PASS line per case, then a SUMMARY line.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
WORK="$(mktemp -d "${TMPDIR:-/tmp}/ebbtop-update-test.XXXXXXXX")"
trap 'rm -rf -- "$WORK"' EXIT

HOME_DIR="$WORK/home"
PKG="$WORK/pkg"
STUB="$WORK/stub"
STATE="$WORK/state"
mkdir -p "$HOME_DIR" "$PKG" "$STUB" "$STATE"
: > "$STATE/calls.log"

pass() { printf 'PASS %s: %s\n' "$1" "$2"; }
fail() { printf 'FAIL %s: %s\n' "$1" "$2" >&2; exit 1; }
reset_state() {
  : > "$STATE/calls.log"
  # The fixture binary reports its own baked version; this file is only the
  # override a test writes to force a mismatch.
  rm -f "$STATE/version"
  echo 1 > "$STATE/serves"
  echo 0 > "$STATE/refuse"
  echo 0 > "$STATE/fail-restart"
  echo 0 > "$STATE/restarts"
  echo 0 > "$STATE/pid"
  echo 0 > "$STATE/pid-seq"
  echo inactive > "$STATE/service"
  rm -f "$STATE/fail-next-restart" "$STATE/restart-exits" \
        "$STATE/reload-fails-after-swap" "$STATE/fail-installed-probe" \
        "$STATE/restart-always-fails" \
        "$STATE/candidate-sha" "$STATE/journal.log"
}

# --- fixture agent ---------------------------------------------------------
# A shell script with the three behaviours the installer uses: --version,
# --probe and a process that stays alive while the installer probes it. The
# probe target is recorded so the harness can prove loopback was used, and the
# version is baked into the file so a swapped binary and the restored one are
# told apart by what --version prints. $STATE/version, when a test writes it,
# overrides the baked line (that is how the mismatch arms work).
make_agent() {
  local tag="${1:-0.3.3}"
  {
    printf '#!/usr/bin/env bash\n'
    printf '# fixture binary %s\n' "$tag"
    printf 'VERSION="ebbtop-agent %s"\n' "$tag"
    cat <<'AGENT'
STATE="${FIX_STATE:?}"
case "${1:-}" in
  --version)
    if [[ -s "$STATE/version" ]]; then cat "$STATE/version"; else echo "$VERSION"; fi ;;
  --probe)
    echo "${2:-}" >> "$STATE/probe.targets"
    if [[ -f "$STATE/fail-installed-probe" \
          && "$0" == "$HOME/services/ebbtop-agent/bin/ebbtop-agent" ]]; then
      echo "probe: failed: the installed release refuses the probe"; exit 1
    fi
    [[ "$(cat "$STATE/serves")" == 1 ]] || { echo "probe: failed: agent is not serving"; exit 1; }
    echo "probe: ok frames=1"; exit 0 ;;
  --pair) exit 0 ;;
  *) sleep 30 ;;
esac
AGENT
  } > "$PKG/ebbtop-agent"
  chmod 755 "$PKG/ebbtop-agent"
}

# --- stubs -----------------------------------------------------------------
cat > "$STUB/systemctl" <<'STUB'
#!/usr/bin/env bash
set -u
STATE="${FIX_STATE:?}"
printf 'systemctl %s\n' "$*" >> "$STATE/calls.log"
[[ "${1:-}" == "--user" ]] && shift
sub="${1:-}"; shift || true
unit="${1:-ebbtop-agent.service}"
case "$sub" in
  daemon-reload)
    if [[ -f "$STATE/reload-fails-after-swap" ]] \
       && [[ "$(sha256sum "$HOME/services/ebbtop-agent/bin/ebbtop-agent" 2>/dev/null | cut -d' ' -f1)" \
             == "$(cat "$STATE/candidate-sha" 2>/dev/null)" ]]; then
      # A unit file this host rejects: the reload fails after the swap.
      echo "systemctl: daemon-reload failed" >&2
      exit 1
    fi
    exit 0 ;;
  enable|disable|reset-failed) exit 0 ;;
  stop)
    echo inactive > "$STATE/service"; echo 0 > "$STATE/pid"; exit 0 ;;
  start|restart)
    file="$HOME/.config/systemd/user/$unit"
    if [[ "$(cat "$STATE/refuse")" == 1 ]] \
       && grep -qE '^(ProtectHostname|MemoryDenyWriteExecute|RestrictSUIDSGID|RestrictRealtime|CapabilityBoundingSet|ProtectClock)=' "$file" 2>/dev/null; then
      # The user manager refuses the hardening: exec dies before the binary
      # starts and systemd keeps restarting it. Naive is-active reads would
      # catch a transient 'active', so the state also records restarts.
      echo 4 > "$STATE/restarts"; echo 0 > "$STATE/pid"; echo activating > "$STATE/service"
      exit 0
    fi
    if [[ "$sub" == restart && -f "$STATE/fail-next-restart" ]]; then
      rm -f "$STATE/fail-next-restart"
      echo 4 > "$STATE/restarts"; echo 0 > "$STATE/pid"; echo failed > "$STATE/service"
      exit 0
    fi
    if [[ "$sub" == restart && -f "$STATE/restart-always-fails" ]]; then
      echo 6 > "$STATE/restarts"; echo 0 > "$STATE/pid"; echo failed > "$STATE/service"
      exit 1
    fi
    if [[ "$sub" == restart && -f "$STATE/restart-exits" ]]; then
      # The unit's process exits as soon as it starts: the manager's restart
      # itself fails and the unit is left failed. One shot, so the restore's
      # own restart can still succeed.
      rm -f "$STATE/restart-exits"
      echo 5 > "$STATE/restarts"; echo 0 > "$STATE/pid"; echo failed > "$STATE/service"
      exit 1
    fi
    # Every start is a new process, so a real restart changes MainPID. The
    # counter is monotonic: a stop in between must not hand the same pid back.
    seq="$(cat "$STATE/pid-seq" 2>/dev/null || echo 0)"
    [[ "$seq" =~ ^[0-9]+$ ]] || seq=0
    seq=$((seq + 1))
    echo "$seq" > "$STATE/pid-seq"
    echo $((4242 + seq)) > "$STATE/pid"
    echo 0 > "$STATE/restarts"
    echo active > "$STATE/service"
    exit 0 ;;
  is-active)
    cat "$STATE/service" 2>/dev/null || echo inactive
    [[ "$(cat "$STATE/service" 2>/dev/null || echo inactive)" == active ]] ;;
  show)
    case "$*" in
      *MainPID*) cat "$STATE/pid" ;;
      *NRestarts*) cat "$STATE/restarts" ;;
      *) echo "argv[]=/lib/systemd/systemd --user ; path=$HOME/services/ebbtop-agent/bin/ebbtop-agent ; ignore_errors=no" ;;
    esac
    exit 0 ;;
  *) exit 0 ;;
esac
STUB

cat > "$STUB/ss" <<'STUB'
#!/usr/bin/env bash
set -u
STATE="${FIX_STATE:?}"
printf 'ss %s\n' "$*" >> "$STATE/calls.log"
port=45976
[[ "$*" =~ :([0-9]+) ]] && port="${BASH_REMATCH[1]}"
addr="$(sed -n 's/^EBBTOP_BIND=//p' "$HOME/services/ebbtop-agent/agent.env" 2>/dev/null | tail -n 1)"
[[ -n "$addr" ]] || addr=203.0.113.9
if [[ "$(cat "$STATE/service" 2>/dev/null || echo inactive)" == active ]]; then
  echo "LISTEN 0 128 ${addr}:${port} 0.0.0.0:* users:((\"ebbtop-agent\",pid=4242,fd=7))"
fi
exit 0
STUB

cat > "$STUB/loginctl" <<'STUB'
#!/usr/bin/env bash
echo yes
STUB
cat > "$STUB/logger" <<'STUB'
#!/usr/bin/env bash
printf '%s\n' "$*" >> "${FIX_STATE:?}/journal.log"
STUB
chmod 755 "$STUB"/*

make_package() {
  local ver="${1:-0.3.3}"
  # The fixtures are built from the committed bytes of these files: a checkout
  # with core.autocrlf=true must not hand the package a CRLF unit or script.
  tr -d '\r' < "$ROOT/deploy/install-agent.sh" > "$PKG/install-agent.sh"
  tr -d '\r' < "$ROOT/deploy/ebbtop-agent.service" > "$PKG/ebbtop-agent.service"
  printf 'version=%s\ntarget=x86_64-unknown-linux-gnu\n' "$ver" > "$PKG/BUILD"
  : > "$PKG/THIRD-PARTY-NOTICES"
  ( cd "$PKG" && sha256sum BUILD ebbtop-agent ebbtop-agent.service THIRD-PARTY-NOTICES > SHA256SUMS )
  chmod 755 "$PKG/install-agent.sh"
}

# Build a release whose binary and BUILD both carry $1, so two releases have
# different bytes on disk as well as different version strings.
build_release() {
  local tag="$1"
  make_agent "$tag"; make_package "$tag"
}

# Put the fixture host in a known pre-upgrade state: $1 installed as the live
# binary, the packaged unit, a healthy service on MainPID 4242 and no fallback
# marker. $PKG is left holding that same release; call build_release with the
# new tag afterwards to stage the upgrade.
install_release() {
  local tag="$1"
  build_release "$tag"
  mkdir -p "$HOME_DIR/services/ebbtop-agent/bin" "$HOME_DIR/.config/systemd/user"
  install -m 755 "$PKG/ebbtop-agent" "$HOME_DIR/services/ebbtop-agent/bin/ebbtop-agent"
  install -m 644 "$PKG/ebbtop-agent.service" "$HOME_DIR/.config/systemd/user/ebbtop-agent.service"
  rm -f "$HOME_DIR/services/ebbtop-agent/bin/ebbtop-agent.bak" \
        "$HOME_DIR/services/ebbtop-agent/bin/ebbtop-agent.new" \
        "$HOME_DIR/.config/systemd/user/ebbtop-agent.service.bak" \
        "$HOME_DIR/services/ebbtop-agent/unit-fallback"
  echo active > "$STATE/service"; echo 4242 > "$STATE/pid"; echo 0 > "$STATE/restarts"
}

run_update() {
  env -i PATH="$STUB:/usr/bin:/bin" HOME="$HOME_DIR" FIX_STATE="$STATE" \
    XDG_RUNTIME_DIR=/run/user/1000 EBBTOP_ADDR=203.0.113.9 \
    EBBTOP_STABILITY_SAMPLES=2 EBBTOP_STABILITY_GAP=0 \
    bash "$PKG/install-agent.sh" --prebuilt --update "$@"
}

# Run one update and keep stdout and stderr apart: the result line is defined
# on stdout, so the harness must not merge the streams to check it. Sets RC.
run_update_capture() {
  local tag="$1"; shift
  RC=0
  env -i PATH="$STUB:/usr/bin:/bin" HOME="$HOME_DIR" FIX_STATE="$STATE" \
    XDG_RUNTIME_DIR=/run/user/1000 EBBTOP_ADDR=203.0.113.9 \
    EBBTOP_STABILITY_SAMPLES=2 EBBTOP_STABILITY_GAP=0 \
    bash "$PKG/install-agent.sh" --prebuilt --update "$@" \
    > "$WORK/$tag.out" 2> "$WORK/$tag.err" || RC=$?
  return 0
}

calls_since() {
  # Read-only is-active/show and ss calls are allowed; a second update must
  # not start, stop, reload, enable or restart anything.
  tail -n "+$(( $1 + 1 ))" "$STATE/calls.log" \
    | grep -cE 'systemctl --user (restart|start|stop|daemon-reload|enable|disable)([[:space:]]|$)' || true
}
before="$(wc -l < "$STATE/calls.log" | tr -d ' ')"

# 1. Fresh named update: candidate probe, unit probe, swap, reminder.
reset_state; make_agent; make_package
: > "$STATE/probe.targets"
out="$(run_update 2>&1)" || fail fresh "installer exited nonzero: $out"
for needle in "candidate: version 0.3.3" "probe: candidate binary ok" \
  "probe: candidate unit started" "stable: installed service MainPID=" \
  "unit: packaged unit" "probe: live service ok" "version: 0.3.3" "active: active" \
  "reminder: weekly journal reminder installed" "result=installed version=0.3.3"; do
  grep -qF "$needle" <<< "$out" || fail fresh "missing '$needle': $out"
done
grep -qE 'stable: installed service MainPID=[0-9]+ NRestarts=0' <<< "$out" \
  || fail fresh "service was not reported stable: $out"
grep -qF '127.0.0.1:45979' "$STATE/probe.targets" \
  || fail fresh "candidate was not probed on loopback: $(cat "$STATE/probe.targets")"
[[ -f "$HOME_DIR/.config/systemd/user/ebbtop-agent-update-reminder.timer" ]] \
  || fail fresh "weekly reminder timer was not installed"
# Plain `enable` only links the unit, so on a host whose user manager is already
# running the timer stays enabled but inactive with no next elapse. The
# installer must both enable and start it in one step.
grep -qE 'systemctl --user enable --now ebbtop-agent-update-reminder\.timer' "$STATE/calls.log" \
  || fail fresh "reminder timer was enabled but not started: $(grep -c reminder "$STATE/calls.log") calls"
[[ -f "$HOME_DIR/.config/systemd/user/ebbtop-agent-candidate.service" ]] \
  && fail fresh "temporary candidate unit was not removed"
[[ "$(cat "$STATE/service")" == active ]] || fail fresh "service is not active"
pass fresh "staged, probed, swapped and installed the weekly reminder"

# 2. Idempotence: a second --update changes nothing.
before="$(wc -l < "$STATE/calls.log" | tr -d ' ')"
out="$(run_update 2>&1)" || fail idempotent "installer exited nonzero: $out"
grep -qF 'already at version 0.3.3; nothing to update' <<< "$out" \
  || fail idempotent "no idempotent report: $out"
[[ "$(tail -n 1 <<< "$out")" == "result=installed version=0.3.3" ]] \
  || fail idempotent "idempotent run did not end with the installed result: $(tail -n 2 <<< "$out")"
[[ "$(calls_since "$before")" == 0 ]] \
  || fail idempotent "second update called systemctl: $(tail -n "+$(( before + 1 ))" "$STATE/calls.log")"
pass idempotent "second run reported already at version and made no service calls"

# 3. Wrong version: the candidate is refused before any swap.
reset_state
echo "ebbtop-agent 0.9.9" > "$STATE/version"   # BUILD still says 0.3.3
before_sha="$(sha256sum "$HOME_DIR/services/ebbtop-agent/bin/ebbtop-agent" | cut -d' ' -f1)"
if out="$(run_update 2>&1)"; then fail wrong-version "broken candidate was accepted: $out"; fi
grep -qF "does not match packaged BUILD '0.3.3'" <<< "$out" \
  || fail wrong-version "no version mismatch report: $out"
[[ "$(sha256sum "$HOME_DIR/services/ebbtop-agent/bin/ebbtop-agent" | cut -d' ' -f1)" == "$before_sha" ]] \
  || fail wrong-version "installed binary changed"
grep -qF 'agent update refused: candidate version' "$STATE/journal.log" \
  || fail wrong-version "failure was not journalled"
pass wrong-version "wrong-version candidate left the previous binary in place"

# 4. Failed candidate probe: still no swap.
reset_state
echo 0 > "$STATE/serves"
before_sha="$(sha256sum "$HOME_DIR/services/ebbtop-agent/bin/ebbtop-agent" | cut -d' ' -f1)"
if out="$(run_update 2>&1)"; then fail probe "failed-probe candidate was accepted: $out"; fi
grep -qF 'loopback probe failed' <<< "$out" || fail probe "no probe failure report: $out"
[[ "$(sha256sum "$HOME_DIR/services/ebbtop-agent/bin/ebbtop-agent" | cut -d' ' -f1)" == "$before_sha" ]] \
  || fail probe "installed binary changed"
grep -qF 'staged candidate failed its loopback probe' "$STATE/journal.log" \
  || fail probe "failure was not journalled"
pass probe "failed probe left the previous binary in place"

# 5. Host that refuses the packaged hardening: keep the working unit.
# The already-installed unit is the known-good one from the service finding:
# same service, without the two capability directives.
reset_state
echo 1 > "$STATE/refuse"
env_sha="$(sha256sum "$HOME_DIR/services/ebbtop-agent/agent.env" | cut -d' ' -f1)"
tok_sha="$(sha256sum "$HOME_DIR/services/ebbtop-agent/ebbtop.token" | cut -d' ' -f1)"
grep -vE '^(CapabilityBoundingSet|ProtectClock|ProtectHostname|MemoryDenyWriteExecute|RestrictSUIDSGID|RestrictRealtime)=' \
  "$PKG/ebbtop-agent.service" > "$HOME_DIR/.config/systemd/user/ebbtop-agent.service"
cp "$HOME_DIR/.config/systemd/user/ebbtop-agent.service" "$WORK/unit.before"
if out="$(run_update 2>&1)"; then :; else fail hardening "upgrade failed on refusing host: $out"; fi
grep -qF 'unit: kept previous unit' <<< "$out" || fail hardening "no fallback report: $out"
grep -qE 'stable: installed service MainPID=[0-9]+ NRestarts=0' <<< "$out" \
  || fail hardening "service was not stable after fallback: $out"
cmp -s "$WORK/unit.before" "$HOME_DIR/.config/systemd/user/ebbtop-agent.service" \
  || fail hardening "previous unit was replaced"
[[ -f "$HOME_DIR/services/ebbtop-agent/unit-fallback" ]] \
  || fail hardening "no fallback marker"
grep -qF 'packaged unit refused or unstable on this host' "$STATE/journal.log" \
  || fail hardening "unit refusal was not journalled"
[[ "$(tail -n 1 <<< "$out")" == "result=installed version=0.3.3" ]] \
  || fail hardening "fallback run did not end with the installed result: $(tail -n 2 <<< "$out")"
[[ "$(sha256sum "$HOME_DIR/services/ebbtop-agent/agent.env" | cut -d' ' -f1)" == "$env_sha" ]] \
  || fail hardening "agent.env was rewritten by the update"
[[ "$(sha256sum "$HOME_DIR/services/ebbtop-agent/ebbtop.token" | cut -d' ' -f1)" == "$tok_sha" ]] \
  || fail hardening "the token file was rewritten by the update"
pass hardening "refusing host kept the working unit and finished with NRestarts=0"

# A re-run on the same refusing host stays idempotent and still names the
# recorded fallback, so the wrapper's unit check accepts it.
out="$(run_update 2>&1)" || fail hardening-rerun "re-run failed: $out"
grep -qF 'already at version 0.3.3; nothing to update' <<< "$out" \
  || fail hardening-rerun "not idempotent on a fallback host: $out"
grep -qF 'unit: kept previous unit' <<< "$out" \
  || fail hardening-rerun "fallback not named on the idempotent path: $out"
pass hardening-rerun "re-run on the refusing host stayed idempotent"

# 6. Service fails after the swap: restore binary and unit, report journal.
reset_state
echo 0 > "$STATE/refuse"
before_sha="$(sha256sum "$HOME_DIR/services/ebbtop-agent/bin/ebbtop-agent" | cut -d' ' -f1)"
# A different release makes this a real swap rather than the idempotent path.
build_release 0.3.4
touch "$STATE/fail-next-restart"
if out="$(run_update 2>&1)"; then fail rollback "unstable service was accepted: $out"; fi
grep -qF 'upgrade failed: service did not reach a stable MainPID' <<< "$out" \
  || fail rollback "no failure report: $out"
grep -qF 'journalctl --user -u ebbtop-agent.service -n 40' <<< "$out" \
  || fail rollback "no journal hint: $out"
[[ "$(sha256sum "$HOME_DIR/services/ebbtop-agent/bin/ebbtop-agent" | cut -d' ' -f1)" == "$before_sha" ]] \
  || fail rollback "previous binary was not restored"
grep -qF 'agent update failed:' "$STATE/journal.log" \
  || fail rollback "rollback was not journalled"
pass rollback "unstable swap restored the previous binary and printed the journal hint"

# 7. Weekly reminder: logs a command when behind, stays quiet when current.
reset_state
reminder="$HOME_DIR/services/ebbtop-agent/bin/agent-update-reminder.sh"
[[ -x "$reminder" ]] || fail reminder "no reminder script installed"
env -i PATH="$STUB:/usr/bin:/bin" HOME="$HOME_DIR" FIX_STATE="$STATE" \
  EBBTOP_RELEASE_VERSION=0.4.0 bash "$reminder"
grep -qF 'agent 0.3.3 is behind release 0.4.0' "$STATE/journal.log" \
  || fail reminder "no journal reminder: $(cat "$STATE/journal.log" 2>/dev/null)"
grep -qF 'bash -s -- --update' "$STATE/journal.log" \
  || fail reminder "upgrade command not in the reminder: $(cat "$STATE/journal.log")"
rm -f "$STATE/journal.log"
env -i PATH="$STUB:/usr/bin:/bin" HOME="$HOME_DIR" FIX_STATE="$STATE" \
  EBBTOP_RELEASE_VERSION=0.3.3 bash "$reminder"
[[ ! -f "$STATE/journal.log" ]] || fail reminder "reminder fired for a current agent"
pass reminder "weekly reminder logs the exact command only when behind"

# 8. The published one-liner really passes --update to the packaged installer.
reset_state
# Case 6 built the 0.3.4 release; install that exact binary and unit so the
# one-liner takes the idempotent path for a host already at the target.
build_release 0.3.4
install -m 755 "$PKG/ebbtop-agent" "$HOME_DIR/services/ebbtop-agent/bin/ebbtop-agent"
echo active > "$STATE/service"
echo 4242 > "$STATE/pid"
cp "$PKG/ebbtop-agent.service" "$HOME_DIR/.config/systemd/user/ebbtop-agent.service"
rm -f "$HOME_DIR/services/ebbtop-agent/unit-fallback"
tar -czf "$WORK/pkg.tar.gz" -C "$PKG" \
  BUILD SHA256SUMS ebbtop-agent ebbtop-agent.service install-agent.sh THIRD-PARTY-NOTICES
# Same rule for the wrapper: run the committed bytes, not the checkout's eol.
tr -d '\r' < "$ROOT/deploy/bootstrap/ebbtop-install.sh" > "$WORK/bootstrap.sh"
out="$(env -i PATH="$STUB:/usr/bin:/bin" HOME="$HOME_DIR" FIX_STATE="$STATE" \
  XDG_RUNTIME_DIR=/run/user/1000 \
  bash "$WORK/bootstrap.sh" --platform linux \
  --archive "$WORK/pkg.tar.gz" --update --yes 2>&1)" \
  || fail bootstrap "bootstrap --update failed: $out"
grep -qF 'bash install-agent.sh --prebuilt --update' <<< "$out" \
  || fail bootstrap "bootstrap did not select the update path: $out"
grep -qE 'already at version|version: ' <<< "$out" \
  || fail bootstrap "bootstrap did not report a version: $out"
pass bootstrap "one-liner --update invokes the safe packaged path"

# 9. (a) Candidate probe fails: refused before the swap, and the caller is told
#    so. The installed binary, the unit and the running process must not move.
reset_state
install_release 0.3.3
build_release 0.3.4
echo 0 > "$STATE/serves"                     # answers --version, fails --probe
install -m 644 "$PKG/ebbtop-agent.service" "$HOME_DIR/.config/systemd/user/ebbtop-agent.service"
cp "$HOME_DIR/.config/systemd/user/ebbtop-agent.service" "$WORK/unit.a-before"
before_sha="$(sha256sum "$HOME_DIR/services/ebbtop-agent/bin/ebbtop-agent" | cut -d' ' -f1)"
before_pid="$(cat "$STATE/pid")"
before_calls="$(wc -l < "$STATE/calls.log" | tr -d ' ')"
run_update_capture a
[[ "$RC" == 1 ]] || fail a "exit code $RC, expected 1: $(cat "$WORK/a.out")"
[[ "$(tail -n 1 "$WORK/a.out")" == "result=rejected-before-swap" ]] \
  || fail a "last stdout line is not the rejection result: $(tail -n 3 "$WORK/a.out")"
grep -qF 'loopback probe failed' "$WORK/a.err" \
  || fail a "no probe failure report: $(cat "$WORK/a.err")"
[[ "$(sha256sum "$HOME_DIR/services/ebbtop-agent/bin/ebbtop-agent" | cut -d' ' -f1)" == "$before_sha" ]] \
  || fail a "installed binary changed"
cmp -s "$WORK/unit.a-before" "$HOME_DIR/.config/systemd/user/ebbtop-agent.service" \
  || fail a "installed unit changed"
[[ "$(cat "$STATE/service")" == active ]] || fail a "service is no longer active"
[[ "$(cat "$STATE/pid")" == "$before_pid" ]] \
  || fail a "MainPID moved: $before_pid -> $(cat "$STATE/pid")"
tail -n "+$(( before_calls + 1 ))" "$STATE/calls.log" | grep -qE 'systemctl --user (restart|start|stop)([[:space:]]|$)' \
  && fail a "the refused candidate touched the service: $(tail -n "+$(( before_calls + 1 ))" "$STATE/calls.log")"
grep -q 'result=rejected-before-swap$' "$STATE/journal.log" \
  || fail a "the result was not journalled: $(cat "$STATE/journal.log" 2>/dev/null)"
pass a "failed candidate probe was refused before the swap and reported: $(tail -n 1 "$WORK/a.out") rc=$RC"

# 10. (b) The restart after the swap fails: the previous release must come
#     back, and the caller must hear restored with the old version.
reset_state
install_release 0.3.3
build_release 0.3.4
before_sha="$(sha256sum "$HOME_DIR/services/ebbtop-agent/bin/ebbtop-agent" | cut -d' ' -f1)"
before_unit="$WORK/unit.b-before"
cp "$HOME_DIR/.config/systemd/user/ebbtop-agent.service" "$before_unit"
touch "$STATE/restart-exits"
run_update_capture b
[[ "$RC" == 1 ]] || fail b "exit code $RC, expected 1: $(cat "$WORK/b.out")"
[[ "$(tail -n 1 "$WORK/b.out")" == "result=restored version=0.3.3" ]] \
  || fail b "last stdout line does not name the restored release: $(tail -n 3 "$WORK/b.out")"
grep -qF 'upgrade failed: the service failed to restart after the swap' "$WORK/b.err" \
  || fail b "the restart failure was not reported: $(cat "$WORK/b.err")"
grep -qF 'install failed; the previous version is running again' "$WORK/b.out" \
  || fail b "the restore was not reported: $(cat "$WORK/b.out")"
[[ "$(sha256sum "$HOME_DIR/services/ebbtop-agent/bin/ebbtop-agent" | cut -d' ' -f1)" == "$before_sha" ]] \
  || fail b "the previous binary was not restored"
cmp -s "$before_unit" "$HOME_DIR/.config/systemd/user/ebbtop-agent.service" \
  || fail b "the previous unit was not restored"
[[ -f "$HOME_DIR/services/ebbtop-agent/bin/ebbtop-agent.new" ]] \
  && fail b "the staged candidate was left behind"
[[ "$(cat "$STATE/service")" == active ]] || fail b "the restored service is not active"
[[ "$(cat "$STATE/restarts")" == 0 ]] || fail b "the restored service is restarting"
grep -q 'result=restored version=0.3.3$' "$STATE/journal.log" \
  || fail b "the result was not journalled: $(cat "$STATE/journal.log" 2>/dev/null)"
pass b "a failed restart after the swap restored the previous release: $(tail -n 1 "$WORK/b.out") rc=$RC"

# 11. (c) A normal upgrade swaps, proves the new service and reports it.
reset_state
install_release 0.3.3
build_release 0.3.4
before_sha="$(sha256sum "$HOME_DIR/services/ebbtop-agent/bin/ebbtop-agent" | cut -d' ' -f1)"
before_pid="$(cat "$STATE/pid")"
run_update_capture c
[[ "$RC" == 0 ]] || fail c "exit code $RC, expected 0: $(cat "$WORK/c.out" "$WORK/c.err")"
[[ "$(tail -n 1 "$WORK/c.out")" == "result=installed version=0.3.4" ]] \
  || fail c "last stdout line does not name the installed release: $(tail -n 3 "$WORK/c.out")"
for needle in 'version: 0.3.4' 'active: active' 'unit: packaged unit' \
  'probe: live service ok' 'reminder: weekly journal reminder installed'; do
  grep -qF "$needle" "$WORK/c.out" || fail c "missing '$needle': $(cat "$WORK/c.out")"
done
[[ "$(sha256sum "$HOME_DIR/services/ebbtop-agent/bin/ebbtop-agent" | cut -d' ' -f1)" \
   == "$(sha256sum "$PKG/ebbtop-agent" | cut -d' ' -f1)" ]] \
  || fail c "the installed binary is not the candidate"
[[ "$(sha256sum "$HOME_DIR/services/ebbtop-agent/bin/ebbtop-agent" | cut -d' ' -f1)" != "$before_sha" ]] \
  || fail c "the installed binary did not change"
after_pid="$(cat "$STATE/pid")"
[[ "$after_pid" != "$before_pid" ]] || fail c "MainPID did not change: $before_pid"
[[ "$(cat "$STATE/restarts")" == 0 ]] || fail c "NRestarts is not zero"
[[ "$(cat "$STATE/service")" == active ]] || fail c "the service is not active"
grep -qE "stable: installed service MainPID=$after_pid NRestarts=0" "$WORK/c.out" \
  || fail c "the stable sample did not name the new MainPID: $(cat "$WORK/c.out")"
grep -q 'result=installed version=0.3.4$' "$STATE/journal.log" \
  || fail c "the result was not journalled: $(cat "$STATE/journal.log" 2>/dev/null)"
pass c "a normal upgrade installed the new release and reported it: $(tail -n 1 "$WORK/c.out") rc=$RC"

# 12. (d) daemon-reload fails after the swap: the other half of the finding.
#     The host must be restored exactly as for a failed restart.
reset_state
install_release 0.3.3
build_release 0.3.4
before_sha="$(sha256sum "$HOME_DIR/services/ebbtop-agent/bin/ebbtop-agent" | cut -d' ' -f1)"
echo "$(sha256sum "$PKG/ebbtop-agent" | cut -d' ' -f1)" > "$STATE/candidate-sha"
touch "$STATE/reload-fails-after-swap"
run_update_capture d
[[ "$RC" == 1 ]] || fail d "exit code $RC, expected 1: $(cat "$WORK/d.out")"
[[ "$(tail -n 1 "$WORK/d.out")" == "result=restored version=0.3.3" ]] \
  || fail d "last stdout line does not name the restored release: $(tail -n 3 "$WORK/d.out")"
grep -qF 'upgrade failed: daemon-reload failed after the swap' "$WORK/d.err" \
  || fail d "the reload failure was not reported: $(cat "$WORK/d.err")"
[[ "$(sha256sum "$HOME_DIR/services/ebbtop-agent/bin/ebbtop-agent" | cut -d' ' -f1)" == "$before_sha" ]] \
  || fail d "the previous binary was not restored"
[[ "$(cat "$STATE/service")" == active ]] || fail d "the restored service is not active"
grep -q 'result=restored version=0.3.3$' "$STATE/journal.log" \
  || fail d "the result was not journalled: $(cat "$STATE/journal.log" 2>/dev/null)"
pass d "a failed daemon-reload after the swap restored the previous release: $(tail -n 1 "$WORK/d.out") rc=$RC"

# 13. (e) The final authenticated probe fails after a stable restart: the last
#     post-swap step before the report, and the same restore must follow.
reset_state
install_release 0.3.3
build_release 0.3.4
before_sha="$(sha256sum "$HOME_DIR/services/ebbtop-agent/bin/ebbtop-agent" | cut -d' ' -f1)"
touch "$STATE/fail-installed-probe"
run_update_capture e
[[ "$RC" == 1 ]] || fail e "exit code $RC, expected 1: $(cat "$WORK/e.out")"
[[ "$(tail -n 1 "$WORK/e.out")" == "result=restored version=0.3.3" ]] \
  || fail e "last stdout line does not name the restored release: $(tail -n 3 "$WORK/e.out")"
grep -qF 'upgrade failed: authenticated probe of the running service failed' "$WORK/e.err" \
  || fail e "the probe failure was not reported: $(cat "$WORK/e.err")"
[[ "$(sha256sum "$HOME_DIR/services/ebbtop-agent/bin/ebbtop-agent" | cut -d' ' -f1)" == "$before_sha" ]] \
  || fail e "the previous binary was not restored"
[[ "$(cat "$STATE/service")" == active ]] || fail e "the restored service is not active"
grep -q 'result=restored version=0.3.3$' "$STATE/journal.log" \
  || fail e "the result was not journalled: $(cat "$STATE/journal.log" 2>/dev/null)"
pass e "a failed final probe restored the previous release: $(tail -n 1 "$WORK/e.out") rc=$RC"

# 14. (f) The restore itself cannot be verified: the fourth result is allowed
#     only here, and it must say so.
reset_state
install_release 0.3.3
build_release 0.3.4
before_sha="$(sha256sum "$HOME_DIR/services/ebbtop-agent/bin/ebbtop-agent" | cut -d' ' -f1)"
touch "$STATE/restart-always-fails"
run_update_capture f
[[ "$RC" == 1 ]] || fail f "exit code $RC, expected 1: $(cat "$WORK/f.out")"
[[ "$(tail -n 1 "$WORK/f.out")" == "result=failed reason=restore-not-verified" ]] \
  || fail f "last stdout line does not name an unverified restore: $(tail -n 3 "$WORK/f.out")"
grep -qF 'restore could not be verified (is-active: failed)' "$WORK/f.out" \
  || fail f "the unverified restore was not reported: $(cat "$WORK/f.out")"
grep -qF 'the previous version could not be restored and verified' "$WORK/f.err" \
  || fail f "no restore failure on stderr: $(cat "$WORK/f.err")"
[[ "$(sha256sum "$HOME_DIR/services/ebbtop-agent/bin/ebbtop-agent" | cut -d' ' -f1)" == "$before_sha" ]] \
  || fail f "the previous binary bytes were not put back"
grep -q 'result=failed reason=restore-not-verified$' "$STATE/journal.log" \
  || fail f "the result was not journalled: $(cat "$STATE/journal.log" 2>/dev/null)"
pass f "an unverifiable restore is reported as failed: $(tail -n 1 "$WORK/f.out") rc=$RC"

# 16. (g) The reminder destination is a directory, so the reminder script write
#     fails after a healthy swap. That is an ancillary failure: the agent must
#     stay installed (exit 0, result=installed), the run must warn that the
#     reminder is NOT installed, and it must not print the installed claim.
reset_state
install_release 0.3.3
build_release 0.3.4
reminder="$HOME_DIR/services/ebbtop-agent/bin/agent-update-reminder.sh"
rm -f "$reminder"
mkdir -p "$reminder"                  # isolated post-swap I/O failure
run_update_capture g
[[ "$RC" == 0 ]] || fail g "exit code $RC, expected 0: $(cat "$WORK/g.out" "$WORK/g.err")"
[[ "$(tail -n 1 "$WORK/g.out")" == "result=installed version=0.3.4" ]] \
  || fail g "last stdout line does not name the installed release: $(tail -n 3 "$WORK/g.out")"
grep -qF 'warning: weekly journal reminder NOT installed' "$WORK/g.err" \
  || fail g "no not-installed warning: $(cat "$WORK/g.err")"
if grep -qF 'reminder: weekly journal reminder installed' "$WORK/g.out" "$WORK/g.err"; then
  fail g "the reminder was falsely reported installed: $(cat "$WORK/g.out" "$WORK/g.err")"
fi
[[ "$(sha256sum "$HOME_DIR/services/ebbtop-agent/bin/ebbtop-agent" | cut -d' ' -f1)" \
   == "$(sha256sum "$PKG/ebbtop-agent" | cut -d' ' -f1)" ]] \
  || fail g "the candidate agent was not left installed"
[[ "$(cat "$STATE/service")" == active ]] || fail g "the installed service is not active"
grep -q 'result=installed version=0.3.4$' "$STATE/journal.log" \
  || fail g "the installed result was not journalled: $(cat "$STATE/journal.log" 2>/dev/null)"
grep -q 'the weekly reminder was not installed' "$STATE/journal.log" \
  || fail g "the reminder failure was not journalled: $(cat "$STATE/journal.log" 2>/dev/null)"
pass g "a failed reminder write warned and still reported the agent installed: $(tail -n 1 "$WORK/g.out") rc=$RC"

printf 'SUMMARY: 16 cases passed\n'
