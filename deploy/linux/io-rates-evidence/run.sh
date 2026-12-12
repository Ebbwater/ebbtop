#!/usr/bin/env bash
# Per-process IO rate evidence (issue #106): one scratch agent, one writer, one
# idle peer, one unreadable-pid control.
#
# Safety: this never touches the installed agent. It runs its own instance on
# an alternate port with its own state directory and its own token, under the
# directive set the packaged unit ships (deploy/ebbtop-agent.service), and it
# prints the live unit's MainPID and NRestarts before and after so the two are
# not confusable.
#
#   BIN=target/release/ebbtop-agent deploy/linux/io-rates-evidence/run.sh
#
# Writes its JSON into $OUT (default ./io-rates-evidence-out):
#   coverage-{plain,packaged,protecthostname}.json   who can read /proc/<pid>/io
#   frames.jsonl                                     one line per 1s wire frame
#   iosample-{io,baseline}.jsonl                     pass duration, same walk
set -euo pipefail

HERE=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$HERE/../../.." && pwd)
BIN=${BIN:-$ROOT/target/release/ebbtop-agent}
OUT=${OUT:-$PWD/io-rates-evidence-out}
STATE=${STATE:-$OUT/state}
PORT=${PORT:-45990}
UNIT=ebbtop-io-rates-evidence
SECS=${SECS:-45}
export XDG_RUNTIME_DIR=${XDG_RUNTIME_DIR:-/run/user/$(id -u)}

[ -x "$BIN" ] || { echo "no agent binary at $BIN (cargo build --release -p ebbtop-agent)" >&2; exit 2; }
mkdir -p "$OUT" "$STATE"
chmod 700 "$STATE"

if [ ! -f "$STATE/token" ]; then
  (umask 077; python3 -c 'import secrets; print(secrets.token_hex(32))' > "$STATE/token")
fi
if [ ! -f "$STATE/agent.env" ]; then
  (umask 077
   {
     printf 'EBBTOP_TOKEN=%s\n' "$(cat "$STATE/token")"
     printf 'EBBTOP_STATE_DIR=%s\n' "$STATE"
     printf 'EBBTOP_AGENT_DISCOVERY=0\n'      # the installed agent owns 45978
     printf 'EBBTOP_BIND=127.0.0.1\n'
     printf 'EBBTOP_AGENT_PROCESSES_TTL_MS=500\n'   # what the installer writes
     printf 'EBBTOP_AGENT_METRICS_TTL_MS=100\n'
   } > "$STATE/agent.env")
fi
TOKEN_FILE=$STATE/token

# The directives the packaged unit really ships. ProtectHostname is measured
# below but is deliberately not in this list, because the unit does not set it.
PACKAGED=(-p NoNewPrivileges=yes -p MemoryDenyWriteExecute=yes
          -p RestrictSUIDSGID=yes -p RestrictRealtime=yes)

live_state() { systemctl --user show -p MainPID -p NRestarts ebbtop-agent | tr '\n' ' '; }
echo "== installed agent before: $(live_state)"

echo "== coverage: plain shell"
EBBTOP_U3_SANDBOX=plain python3 "$HERE/io_rates_coverage.py" | tee "$OUT/coverage-plain.json"
echo "== coverage: packaged directive set"
systemd-run --user --collect --pipe --wait --unit="io-cov-packaged-$$" "${PACKAGED[@]}" \
  -p Environment=EBBTOP_U3_SANDBOX=packaged \
  python3 "$HERE/io_rates_coverage.py" | tee "$OUT/coverage-packaged.json"
echo "== coverage: packaged + ProtectHostname=yes (not shipped; shows why)"
systemd-run --user --collect --pipe --wait --unit="io-cov-protect-$$" "${PACKAGED[@]}" \
  -p ProtectHostname=yes \
  -p Environment=EBBTOP_U3_SANDBOX=packaged+ProtectHostname \
  python3 "$HERE/io_rates_coverage.py" | tee "$OUT/coverage-protecthostname.json"

# Controlled writer at ~20 MiB/s of O_DIRECT 1 MiB blocks, plus an idle peer and
# pid 1 (an unreadable row on a non-root agent) as controls.
python3 "$HERE/io_rates_writer.py" "$OUT/writer.bin" $((SECS + 30)) 20 > "$OUT/writer.line" 2>&1 &
WRITER=$!
sleep 300 & IDLE=$!
sleep 1
WPID=$(sed -n 's/^writer pid=\([0-9]*\).*/\1/p' "$OUT/writer.line")
[ -n "$WPID" ] || { echo "writer did not start: $(cat "$OUT/writer.line")" >&2; exit 1; }
echo "== writer pid $WPID, idle peer pid $IDLE"

echo "== scratch agent on 127.0.0.1:$PORT (installed agent untouched)"
systemctl --user stop "$UNIT" 2>/dev/null || true
systemctl --user reset-failed "$UNIT" 2>/dev/null || true
systemd-run --user --unit="$UNIT" --collect "${PACKAGED[@]}" \
  -p EnvironmentFile="$STATE/agent.env" \
  --setenv=EBBTOP_PORT="$PORT" \
  "$BIN" --bind 127.0.0.1 --port "$PORT" >/dev/null
for _ in $(seq 1 60); do
  if "$BIN" --probe "127.0.0.1:$PORT" --token-file "$TOKEN_FILE" --timeout-ms 500 \
       > "$OUT/probe.txt" 2>&1; then break; fi
  sleep 0.5
done
echo "== probe: $(cat "$OUT/probe.txt")"

echo "== ${SECS} wire frames at 1s"
python3 "$HERE/io_rates_wire_probe.py" --port "$PORT" --token-file "$TOKEN_FILE" \
  --seconds "$SECS" --interval 1.0 \
  --watch "$WPID:writer" --watch "$IDLE:idle" --watch "1:pid1" \
  --out "$OUT/frames.jsonl" > "$OUT/frames.stdout.jsonl"
tail -1 "$OUT/frames.stdout.jsonl" | tee "$OUT/frames-summary.json"

systemctl --user stop "$UNIT" 2>/dev/null || true
kill "$WRITER" "$IDLE" 2>/dev/null || true
wait "$WRITER" "$IDLE" 2>/dev/null || true
rm -f "$OUT/writer.bin"

echo "== pass duration: --io-sample io, packaged directives, 20s"
systemd-run --user --collect --pipe --wait --unit="io-sample-$$" "${PACKAGED[@]}" \
  -p EnvironmentFile="$STATE/agent.env" \
  "$BIN" --io-sample 20 --io-sample-mode io --io-sample-top 3 \
  > "$OUT/iosample-io.jsonl" 2>"$OUT/iosample-io.err" || true
echo "== pass duration: --io-sample baseline (same walk, no io open), 20s"
systemd-run --user --collect --pipe --wait --unit="io-base-$$" "${PACKAGED[@]}" \
  -p EnvironmentFile="$STATE/agent.env" \
  "$BIN" --io-sample 20 --io-sample-mode baseline --io-sample-top 3 \
  > "$OUT/iosample-baseline.jsonl" 2>"$OUT/iosample-baseline.err" || true

echo "== installed agent after:  $(live_state)"
echo "== raw evidence in $OUT"
