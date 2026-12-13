#!/usr/bin/env bash
# Smoke-test the release agent binary inside a container whose glibc is OLDER
# than the build host's, on that container's own network. Nothing here touches
# the installed agent: the candidate binds loopback inside the container and
# every request comes from inside the same container, so no host port is opened
# and the live unit on 45976 is never a peer.
#
#   bash deploy/linux/smoke-glibc-floor.sh <binary> [image ...]
#
# Default images: debian:12 (glibc 2.36) and ubuntu:22.04 (glibc 2.35) - the two
# hosts the old GLIBC_2.39 artifact refused. Both are the same release the
# installer targets, so the glibc printed is the one the host would have.
#
# Each case proves, from inside the container:
#   1. the binary loads on that glibc at all (the old floor failed here, with
#      "GLIBC_2.39 not found");
#   2. `--version` prints the packaged version;
#   3. it serves an authenticated metrics frame to its own `--probe`, and that
#      frame carries the `gpus` key (a GPU *value* is not expected: the
#      container has no driver and no device nodes);
#   4. it serves a non-empty process table over the WebSocket, decoded with the
#      protocol's own field numbers (crates/ebbtop-agent/proto/processes.proto),
#      and that table names the agent process itself;
#   5. it serves one process-detail frame for the agent's own pid.
#
# A container has no NVIDIA driver, so these PASS lines say nothing about GPU
# collection. That is measured on the host by the optional last stage below,
# which the caller opts into with EBBTOP_SMOKE_HOST_GPU=1.
#
# The container gets network access only to install python3 (used to decode the
# protobuf table); the agent itself binds 127.0.0.1 inside that netns.
set -euo pipefail

BIN="${1:?usage: $0 <ebbtop-agent binary> [image ...]}"
shift || true
IMAGES=("$@")
[[ ${#IMAGES[@]} -gt 0 ]] || IMAGES=(docker.io/library/debian:12 docker.io/library/ubuntu:22.04)

[[ -x "$BIN" ]] || { echo "smoke: $BIN is not executable" >&2; exit 1; }
BIN="$(cd "$(dirname "$BIN")" && pwd)/$(basename "$BIN")"
command -v podman >/dev/null 2>&1 || { echo "smoke: podman is required" >&2; exit 1; }
command -v objdump >/dev/null 2>&1 || { echo "smoke: objdump is required" >&2; exit 1; }

PORT="${EBBTOP_SMOKE_PORT:-45991}"
VERSION="$("$BIN" --version | awk '{print $2}')"
FLOOR="$(objdump -T "$BIN" | grep -o 'GLIBC_[0-9.]*' | sort -Vu | tail -n 1)"
echo "smoke: candidate $BIN"
echo "smoke: version $VERSION glibc floor ${FLOOR:-unknown (not a glibc ELF)}"

fail() { echo "smoke: FAIL $1: $2" >&2; exit 1; }

INNER="$(cat <<'INNER_SH'
set -eu
say() { printf '%s\n' "$*"; }
say "os=$(sed -n 's/^PRETTY_NAME="\(.*\)"/\1/p' /etc/os-release | head -1)"

# python3 only decodes the table; install it before the libc reading so the
# libc printed below is the one that actually runs the agent. The full
# `python3` package is required, not `python3-minimal`: Debian's minimal build
# omits asyncio/gzip from the stdlib and the decoder needs both.
if ! python3 -c 'import asyncio, gzip, json, struct' >/dev/null 2>&1; then
  (apt-get -qq update && apt-get -qq install -y --no-install-recommends python3) >/dev/null 2>&1 \
    || { say "python3-install=failed"; exit 1; }
fi
python3 -c 'import asyncio, gzip, json, struct' || { say "python3-incomplete"; exit 1; }
LIBC="$(ldd --version 2>/dev/null | head -1 | awk '{print $NF}')"
say "libc=$LIBC"

# The binary is mounted read-only; copy it so the copy is what runs.
cp /opt/ebbtop-agent /tmp/ebbtop-agent && chmod 755 /tmp/ebbtop-agent
say "version=$(/tmp/ebbtop-agent --version | awk '{print $2}')"

EBBTOP_TOKEN="$EBBTOP_TOKEN" EBBTOP_AGENT_DISCOVERY=0 \
  /tmp/ebbtop-agent --bind 127.0.0.1 --port "$EBBTOP_PORT" > /tmp/agent.log 2>&1 &
AGENT_PID=$!
trap 'kill "$AGENT_PID" 2>/dev/null || true' EXIT

# Wait for the listener. A load-time GLIBC error exits the process instead,
# which is reported with the loader's own words from /tmp/agent.log.
hexport="$(printf '%04X' "$EBBTOP_PORT")"
listening=0
for _ in $(seq 1 60); do
  if awk -v p=":$hexport" 'NR>1 && $2 ~ p"$" {found=1} END{exit !found}' /proc/net/tcp; then
    listening=1; break
  fi
  if ! kill -0 "$AGENT_PID" 2>/dev/null; then
    say "agent-exited=early"; sed -n '1,5p' /tmp/agent.log; exit 1
  fi
  sleep 0.2
done
[ "$listening" = 1 ] || { say "agent-never-listened"; sed -n '1,5p' /tmp/agent.log; exit 1; }
say "listening=yes"
printf '%s' "$EBBTOP_TOKEN" > /tmp/token && chmod 600 /tmp/token
probe="$(/tmp/ebbtop-agent --probe "127.0.0.1:$EBBTOP_PORT" --token-file /tmp/token || true)"
say "probe=$probe"

/tmp/ebbtop-agent --probe "127.0.0.1:$EBBTOP_PORT" --token-file /tmp/token --dump-metrics > /tmp/metrics.json
say "metrics_bytes=$(wc -c < /tmp/metrics.json | tr -d ' ')"

# The process table answers protobuf, so the agent's own JSON dump cannot show
# it: speak the WebSocket directly and decode with the protocol's field numbers.
cat > /tmp/table.py <<'PY'
import asyncio, base64, gzip, json, os, struct, sys

port, agent_pid = int(sys.argv[1]), int(sys.argv[2])
with open("/tmp/token") as fh:
    token = fh.read().strip()


def varint(buf, i):
    shift = out = 0
    while True:
        b = buf[i]; i += 1
        out |= (b & 0x7F) << shift
        shift += 7
        if not b & 0x80:
            return out, i


def fields(buf):
    i, out = 0, []
    while i < len(buf):
        key, i = varint(buf, i)
        num, wire = key >> 3, key & 7
        if wire == 0:
            val, i = varint(buf, i)
        elif wire == 2:
            size, i = varint(buf, i)
            val = buf[i:i + size]; i += size
        elif wire == 5:
            val = struct.unpack("<I", buf[i:i + 4])[0]; i += 4
        elif wire == 1:
            val = struct.unpack("<Q", buf[i:i + 8])[0]; i += 8
        else:
            raise SystemExit("unsupported wire type %d" % wire)
        out.append((num, wire, val))
    return out


class Conn:
    """Minimal RFC 6455 client: the agent's own probe does the same job, but it
    prints a status line, and this needs the raw body to decode the table."""

    def __init__(self, reader, writer):
        self.reader, self.writer, self.buf = reader, writer, b""

    async def fill(self, n):
        while len(self.buf) < n:
            chunk = await self.reader.read(65536)
            if not chunk:
                raise SystemExit("connection closed by the agent")
            self.buf += chunk

    async def read_frame(self):
        await self.fill(2)
        opcode = self.buf[0] & 0x0F
        length = self.buf[1] & 0x7F
        offset = 2
        if length == 126:
            await self.fill(4)
            length = struct.unpack(">H", self.buf[2:4])[0]
            offset = 4
        elif length == 127:
            await self.fill(10)
            length = struct.unpack(">Q", self.buf[2:10])[0]
            offset = 10
        await self.fill(offset + length)
        data = self.buf[offset:offset + length]
        self.buf = self.buf[offset + length:]
        if opcode == 0x2 and data[:2] == b"\x1f\x8b":
            data = gzip.decompress(data)
        return opcode, data


async def one(request):
    reader, writer = await asyncio.open_connection("127.0.0.1", port)
    # RFC 6455 needs a per-connection nonce and the server echoes it back in
    # Sec-WebSocket-Accept; it carries no secret, so any 16 random bytes do.
    key = base64.b64encode(os.urandom(16)).decode()
    # Named http_head, not `request`: this function's argument is the protocol
    # message that goes into the WebSocket frame below, and shadowing it would
    # send the handshake text as the request.
    http_head = (
        "GET /ws HTTP/1.1\r\nHost: 127.0.0.1:%d\r\n"
        "Authorization: Bearer %s\r\n"
        "Upgrade: websocket\r\nConnection: Upgrade\r\n"
        "Sec-WebSocket-Key: %s\r\nSec-WebSocket-Version: 13\r\n\r\n"
    ) % (port, token, key)
    writer.write(http_head.encode())
    await writer.drain()

    conn = Conn(reader, writer)
    while b"\r\n\r\n" not in conn.buf:
        await conn.fill(len(conn.buf) + 1)
    head, _, conn.buf = conn.buf.partition(b"\r\n\r\n")
    status = head.split(b"\r\n", 1)[0]
    if b" 101 " not in status + b" ":
        raise SystemExit("handshake refused: %r" % status)
    # Header names are case-insensitive; this agent writes them lowercased.
    if b"sec-websocket-accept:" not in head.lower():
        raise SystemExit("handshake carried no accept header")

    payload = request.encode()
    mask = os.urandom(4)
    masked = bytes(b ^ mask[i % 4] for i, b in enumerate(payload))
    n = len(payload)
    head_bytes = bytes([0x81, 0x80 | n]) if n < 126 \
        else bytes([0x81, 0x80 | 126]) + struct.pack(">H", n)
    writer.write(head_bytes + mask + masked)
    await writer.drain()
    opcode, data = await conn.read_frame()
    writer.close()
    return opcode, data


def guarded(coro):
    """Every exchange is bounded: a hang must fail the smoke, not stall it."""
    return asyncio.run(asyncio.wait_for(coro, timeout=30))


opcode, body = guarded(one("get_processes"))
if opcode != 0x2:
    raise SystemExit("get_processes answered opcode %d, expected binary" % opcode)
top = fields(body)
count = next((v for n, w, v in top if n == 1 and w == 0), 0)
rows = [v for n, w, v in top if n == 2 and w == 2]
pids = []
for row in rows:
    pid = next((v for n, w, v in fields(row) if n == 1 and w == 0), None)
    if pid is not None:
        pids.append(pid)
print("proc_rows=%d" % len(rows))
print("proc_count=%d" % count)
print("proc_agent=%s" % ("yes" if agent_pid in pids else "no"))
if not rows:
    raise SystemExit("empty process table")

# One process-detail frame. Ask for the agent's own pid rather than pids[0]:
# the table is in protobuf field order, so its first row can be a kernel thread
# that has no /proc detail, and the check would fail for a reason that has
# nothing to do with the C library.
opcode, body = guarded(one("get_process_metrics:%d" % agent_pid))
# The reply can arrive as a text frame or as a gzipped binary frame depending
# on its size, so decode it as JSON either way rather than keying on the opcode.
try:
    detail = json.loads(body.decode("utf-8", "replace"))
except ValueError:
    detail = {}
proc = detail.get("process") or {}
print("proc_detail=%s" % ("yes" if proc.get("pid") == agent_pid else "no"))
if proc.get("pid") != agent_pid:
    print("proc_detail_body=%r agent_pid=%d" % (body[:200], agent_pid))
PY

python3 /tmp/table.py "$EBBTOP_PORT" "$AGENT_PID"
grep -q '^[[:space:]]*$' /tmp/metrics.json 2>/dev/null || true
python3 - "/tmp/metrics.json" <<'PY'
import json, sys
m = json.load(open(sys.argv[1]))
print("gpu_key=%s" % ("present" if "gpus" in m else "missing"))
print("metric_keys=%d" % len(m))
PY
INNER_SH
)"

for image in "${IMAGES[@]}"; do
  echo "smoke: --- $image"
  out="$(podman run --rm \
    -v "$BIN:/opt/ebbtop-agent:ro,Z" \
    -e EBBTOP_PORT="$PORT" \
    -e EBBTOP_TOKEN=smoke-only-not-a-credential \
    "$image" sh -c "$INNER" 2>&1)" || { echo "$out"; fail "$image" "container run exited non-zero"; }
  echo "$out"

  libc="$(sed -n 's/^libc=//p' <<<"$out")"
  ver="$(sed -n 's/^version=//p' <<<"$out" | tail -1)"
  [[ "$ver" == "$VERSION" ]] || fail "$image" "--version printed '$ver', expected '$VERSION'"
  [[ -n "$libc" ]] || fail "$image" "could not read the container's glibc version"
  grep -qx 'listening=yes' <<<"$out" || fail "$image" "the agent never opened its listener"
  grep -qx 'probe=probe: ok frames=1' <<<"$out" \
    || fail "$image" "the probe was not ok: $(sed -n 's/^probe=/probe: /p' <<<"$out")"
  grep -qx 'gpu_key=present' <<<"$out" || fail "$image" "the metrics frame carries no gpus key"
  rows="$(sed -n 's/^proc_rows=//p' <<<"$out")"
  [[ "$rows" =~ ^[0-9]+$ ]] && (( rows > 0 )) || fail "$image" "process table is empty ($rows rows)"
  grep -qx 'proc_agent=yes' <<<"$out" || fail "$image" "the process table does not name the agent process"
  grep -qx 'proc_detail=yes' <<<"$out" || fail "$image" "the process-detail frame failed"
  echo "smoke: PASS $image glibc $libc version $ver rows $rows"
done

if [[ "${EBBTOP_SMOKE_HOST_GPU:-0}" == "1" ]]; then
  echo "smoke: --- host GPU collection (EBBTOP_SMOKE_HOST_GPU=1)"
  tmp="$(mktemp -d "${TMPDIR:-/tmp}/ebbtop-smoke.XXXXXX")"
  host_port="$((PORT + 1))"
  token="$(grep -m1 -E '^(EBBTOP|SOCKTOP)_TOKEN=' "$HOME/services/ebbtop-agent/agent.env" | cut -d= -f2)"
  printf '%s' "$token" > "$tmp/token" && chmod 600 "$tmp/token"
  EBBTOP_TOKEN="$token" EBBTOP_AGENT_DISCOVERY=0 EBBTOP_STATE_DIR="$tmp" \
    "$BIN" --bind 127.0.0.1 --port "$host_port" > "$tmp/log" 2>&1 &
  host_pid=$!
  trap 'kill "$host_pid" 2>/dev/null || true; rm -rf -- "$tmp"' EXIT
  ok=0
  for _ in $(seq 1 60); do
    if "$BIN" --probe "127.0.0.1:$host_port" --token-file "$tmp/token" >/dev/null 2>&1; then ok=1; break; fi
    sleep 0.2
  done
  (( ok )) || fail host-gpu "the candidate never answered on the host: $(cat "$tmp/log")"
  "$BIN" --probe "127.0.0.1:$host_port" --token-file "$tmp/token" --dump-metrics > "$tmp/metrics.json"
  gpus="$(python3 -c 'import json,sys; print(len(json.load(open(sys.argv[1])).get("gpus") or []))' "$tmp/metrics.json")"
  model="$(python3 -c 'import json,sys; g=json.load(open(sys.argv[1])).get("gpus") or []; print(g[0].get("name","") if g else "")' "$tmp/metrics.json")"
  kill "$host_pid" 2>/dev/null || true
  (( gpus > 0 )) || fail host-gpu "the candidate reported no GPU on a host with a working driver"
  echo "smoke: PASS host GPU collection: $gpus device(s), $model"
fi

echo "smoke: all images passed for version $VERSION floor ${FLOOR:-unknown}"
