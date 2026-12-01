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
  echo "ebbtop-agent 0.3.3" > "$STATE/version"
  echo 1 > "$STATE/serves"
  echo 0 > "$STATE/refuse"
  echo 0 > "$STATE/fail-restart"
  echo 0 > "$STATE/restarts"
  echo 0 > "$STATE/pid"
  echo inactive > "$STATE/service"
  rm -f "$STATE/fail-next-restart" "$STATE/journal.log"
}

# --- fixture agent ---------------------------------------------------------
# A shell script with the three behaviours the installer uses: --version,
# --probe and a process that stays alive while the installer probes it. The
# probe target is recorded so the harness can prove loopback was used.
make_agent() {
  cat > "$PKG/ebbtop-agent" <<'AGENT'
#!/usr/bin/env bash
STATE="${FIX_STATE:?}"
case "${1:-}" in
  --version) cat "$STATE/version" ;;
  --probe)
    echo "${2:-}" >> "$STATE/probe.targets"
    [[ "$(cat "$STATE/serves")" == 1 ]] || { echo "probe: failed: agent is not serving"; exit 1; }
    echo "probe: ok frames=1"; exit 0 ;;
  --pair) exit 0 ;;
  *) sleep 30 ;;
esac
AGENT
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
  daemon-reload|enable|disable|reset-failed) exit 0 ;;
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
    echo 0 > "$STATE/restarts"
    echo 4242 > "$STATE/pid"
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
  cp "$ROOT/deploy/install-agent.sh" "$PKG/install-agent.sh"
  cp "$ROOT/deploy/ebbtop-agent.service" "$PKG/ebbtop-agent.service"
  printf 'version=0.3.3\ntarget=x86_64-unknown-linux-gnu\n' > "$PKG/BUILD"
  : > "$PKG/THIRD-PARTY-NOTICES"
  ( cd "$PKG" && sha256sum BUILD ebbtop-agent ebbtop-agent.service THIRD-PARTY-NOTICES > SHA256SUMS )
  chmod 755 "$PKG/install-agent.sh"
}

run_update() {
  env -i PATH="$STUB:/usr/bin:/bin" HOME="$HOME_DIR" FIX_STATE="$STATE" \
    XDG_RUNTIME_DIR=/run/user/1000 EBBTOP_ADDR=100.99.193.22 \
    EBBTOP_STABILITY_SAMPLES=2 EBBTOP_STABILITY_GAP=0 \
    bash "$PKG/install-agent.sh" --prebuilt --update "$@"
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
  "probe: candidate unit started" "stable: installed service MainPID=4242 NRestarts=0" \
  "unit: packaged unit" "probe: live service ok" "version: 0.3.3" "active: active" \
  "reminder: weekly journal reminder installed"; do
  grep -qF "$needle" <<< "$out" || fail fresh "missing '$needle': $out"
done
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
# The already-installed unit is the known-good one from the k-server finding:
# same service, without the two capability directives.
reset_state
echo 1 > "$STATE/refuse"
grep -vE '^(CapabilityBoundingSet|ProtectClock|ProtectHostname|MemoryDenyWriteExecute|RestrictSUIDSGID|RestrictRealtime)=' \
  "$PKG/ebbtop-agent.service" > "$HOME_DIR/.config/systemd/user/ebbtop-agent.service"
cp "$HOME_DIR/.config/systemd/user/ebbtop-agent.service" "$WORK/unit.before"
if out="$(run_update 2>&1)"; then :; else fail hardening "upgrade failed on refusing host: $out"; fi
grep -qF 'unit: kept previous unit' <<< "$out" || fail hardening "no fallback report: $out"
grep -qF 'stable: installed service MainPID=4242 NRestarts=0' <<< "$out" \
  || fail hardening "service was not stable after fallback: $out"
cmp -s "$WORK/unit.before" "$HOME_DIR/.config/systemd/user/ebbtop-agent.service" \
  || fail hardening "previous unit was replaced"
[[ -f "$HOME_DIR/services/ebbtop-agent/unit-fallback" ]] \
  || fail hardening "no fallback marker"
grep -qF 'packaged unit refused or unstable on this host' "$STATE/journal.log" \
  || fail hardening "unit refusal was not journalled"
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
# A different candidate makes this a real swap rather than the idempotent path.
printf 'version=0.3.4\ntarget=x86_64-unknown-linux-gnu\n' > "$PKG/BUILD"
echo "ebbtop-agent 0.3.4" > "$STATE/version"
( cd "$PKG" && sha256sum BUILD ebbtop-agent ebbtop-agent.service THIRD-PARTY-NOTICES > SHA256SUMS )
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
# Case 6 changed the package to 0.3.4; keep the fixture binary's reported
# version in step and the service active so this is the idempotent path.
echo "ebbtop-agent 0.3.4" > "$STATE/version"
echo active > "$STATE/service"
echo 4242 > "$STATE/pid"
cp "$PKG/ebbtop-agent.service" "$HOME_DIR/.config/systemd/user/ebbtop-agent.service"
rm -f "$HOME_DIR/services/ebbtop-agent/unit-fallback"
tar -czf "$WORK/pkg.tar.gz" -C "$PKG" \
  BUILD SHA256SUMS ebbtop-agent ebbtop-agent.service install-agent.sh THIRD-PARTY-NOTICES
out="$(env -i PATH="$STUB:/usr/bin:/bin" HOME="$HOME_DIR" FIX_STATE="$STATE" \
  XDG_RUNTIME_DIR=/run/user/1000 \
  bash "$ROOT/deploy/bootstrap/ebbtop-install.sh" --platform linux \
  --archive "$WORK/pkg.tar.gz" --update --yes 2>&1)" \
  || fail bootstrap "bootstrap --update failed: $out"
grep -qF 'bash install-agent.sh --prebuilt --update' <<< "$out" \
  || fail bootstrap "bootstrap did not select the update path: $out"
grep -qE 'already at version|version: ' <<< "$out" \
  || fail bootstrap "bootstrap did not report a version: $out"
pass bootstrap "one-liner --update invokes the safe packaged path"

printf 'SUMMARY: 9 cases passed\n'
