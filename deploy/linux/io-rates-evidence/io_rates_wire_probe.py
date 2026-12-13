#!/usr/bin/env python3
"""Read-only wire probe for per-process IO rate evidence (EbbTop issue #106).

Speaks the agent's WebSocket protocol over the standard library only: one
request in flight (`get_processes`), one reply frame per request, protobuf
`Processes` (gzipped above 768 bytes). It prints one JSON line per frame and a
summary line last, so a ranking or a coverage claim can be read off the wire
rather than out of the agent's internals. Never prints the token.

  python3 io_rates_wire_probe.py --port 45976 --token-file TOKEN [--seconds 45]
                                [--watch PID:label ...] [--out frames.jsonl]

The emitted `write_rank` is exactly what the process table shows when it is
sorted high-first on the IO write column: 1 is the top row.
"""
import argparse
import base64
import gzip
import json
import os
import socket
import struct
import sys
import time


# ---- minimal WebSocket client (RFC 6455, text/binary, client-masked) ----

class Ws:
    def __init__(self, host, port, path, timeout=10.0, token=None):
        if token and ("\r" in token or "\n" in token):
            raise ValueError("token contains a newline; refusing header injection")
        auth = f"Authorization: Bearer {token}\r\n" if token else ""
        self.sock = socket.create_connection((host, port), timeout=timeout)
        self.sock.settimeout(timeout)
        key = base64.b64encode(os.urandom(16)).decode()
        req = (
            f"GET {path} HTTP/1.1\r\n"
            f"Host: {host}:{port}\r\n"
            f"{auth}"
            "Upgrade: websocket\r\n"
            "Connection: Upgrade\r\n"
            f"Sec-WebSocket-Key: {key}\r\n"
            "Sec-WebSocket-Version: 13\r\n"
            "\r\n"
        )
        self.sock.sendall(req.encode())
        buf = b""
        while b"\r\n\r\n" not in buf:
            chunk = self.sock.recv(4096)
            if not chunk:
                raise ConnectionError("connection closed during upgrade")
            buf += chunk
        head, _, rest = buf.partition(b"\r\n\r\n")
        status = head.split(b"\r\n", 1)[0]
        if b" 101" not in status:
            raise ConnectionError(f"upgrade refused: {status!r}")
        self.buf = rest

    def _recv(self, n):
        while len(self.buf) < n:
            chunk = self.sock.recv(65536)
            if not chunk:
                raise ConnectionError("connection closed")
            self.buf += chunk
        out, self.buf = self.buf[:n], self.buf[n:]
        return out

    def _send_frame(self, opcode, payload):
        mask = os.urandom(4)
        header = bytearray([0x80 | opcode])
        n = len(payload)
        if n < 126:
            header.append(0x80 | n)
        elif n < (1 << 16):
            header.append(0x80 | 126)
            header += struct.pack("!H", n)
        else:
            header.append(0x80 | 127)
            header += struct.pack("!Q", n)
        header += mask
        masked = bytes(b ^ mask[i % 4] for i, b in enumerate(payload))
        self.sock.sendall(bytes(header) + masked)

    def send_text(self, text):
        self._send_frame(0x1, text.encode())

    def recv_message(self):
        while True:
            b0, b1 = self._recv(2)
            opcode = b0 & 0x0F
            n = b1 & 0x7F
            if n == 126:
                n = struct.unpack("!H", self._recv(2))[0]
            elif n == 127:
                n = struct.unpack("!Q", self._recv(8))[0]
            payload = self._recv(n) if n else b""
            if opcode == 0x8:
                raise ConnectionError("server closed the socket")
            if opcode == 0x9:
                self._send_frame(0xA, payload)  # pong, so a long run stays up
                continue
            if opcode == 0xA:
                continue
            return opcode, payload

    def close(self):
        try:
            self.sock.close()
        except OSError:
            pass


# ---- minimal protobuf decoding (only the fields this measurement reads) ----

def read_varint(buf, i):
    shift = 0
    val = 0
    while True:
        b = buf[i]
        i += 1
        val |= (b & 0x7F) << shift
        if not (b & 0x80):
            return val, i
        shift += 7


def fields(buf):
    i = 0
    n = len(buf)
    while i < n:
        key, i = read_varint(buf, i)
        fno, wt = key >> 3, key & 7
        if wt == 0:
            v, i = read_varint(buf, i)
        elif wt == 1:
            v = buf[i:i + 8]
            i += 8
        elif wt == 2:
            ln, i = read_varint(buf, i)
            v = buf[i:i + ln]
            i += ln
        elif wt == 5:
            v = buf[i:i + 4]
            i += 4
        else:
            raise ValueError(f"wire type {wt} at field {fno}")
        yield fno, wt, v


def decode_process(buf):
    p = {"pid": 0, "name": "", "cpu": 0.0, "mem": 0, "user": "", "state": "",
         "start_time_ms": 0, "cgroup": "", "io_read_bps": None,
         "io_write_bps": None}
    for fno, _wt, v in fields(buf):
        if fno == 1:
            p["pid"] = v
        elif fno == 2:
            p["name"] = v.decode("utf-8", "replace")
        elif fno == 3:
            p["cpu"] = struct.unpack("<f", v)[0]
        elif fno == 4:
            p["mem"] = v
        elif fno == 5:
            p["user"] = v.decode("utf-8", "replace")
        elif fno == 6:
            p["state"] = v.decode("utf-8", "replace")
        elif fno == 7:
            p["start_time_ms"] = v
        elif fno == 8:
            p["cgroup"] = v.decode("utf-8", "replace")
        elif fno == 9:
            p["io_read_bps"] = v
        elif fno == 10:
            p["io_write_bps"] = v
    return p


def decode_processes(payload):
    count, rows, sampled = 0, [], 0
    for fno, _wt, v in fields(payload):
        if fno == 1:
            count = v
        elif fno == 2:
            rows.append(decode_process(v))
        elif fno == 3:
            sampled = v
    return {"process_count": count, "rows": rows, "sampled_at_ms": sampled}


def unwrap(opcode, payload):
    if opcode == 0x1:
        raise ValueError("processes frame arrived as text")
    b = payload
    if b[:2] == b"\x1f\x8b":
        b = gzip.decompress(b)
    return b


def pct(xs, q):
    return xs[min(len(xs) - 1, int(q * len(xs)))]


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--host", default="127.0.0.1")
    ap.add_argument("--port", type=int, required=True)
    ap.add_argument("--token-file", required=True)
    ap.add_argument("--seconds", type=float, default=40.0)
    ap.add_argument("--interval", type=float, default=1.0)
    ap.add_argument("--watch", action="append", default=[])
    ap.add_argument("--out")
    args = ap.parse_args()

    token = open(args.token_file).read().strip()
    watch = {}
    for w in args.watch:
        pid, _, label = w.partition(":")
        watch[int(pid)] = label or str(pid)

    out = open(args.out, "w") if args.out else None
    ws = Ws(args.host, args.port, "/ws", token=token)
    frames = []
    prev_sampled = None
    prev_writer = object()
    try:
        end = time.monotonic() + args.seconds
        tick = 0
        while time.monotonic() < end:
            tick += 1
            t0 = time.monotonic()
            ws.send_text("get_processes")
            opcode, payload = ws.recv_message()
            rtt_ms = (time.monotonic() - t0) * 1000.0
            p = decode_processes(unwrap(opcode, payload))
            rows = p["rows"]
            fresh = p["sampled_at_ms"] != prev_sampled
            prev_sampled = p["sampled_at_ms"]
            ranked_all = sorted(
                (r for r in rows if r["io_write_bps"] is not None),
                key=lambda r: (-r["io_write_bps"], r["pid"]))
            rank = {r["pid"]: i + 1 for i, r in enumerate(ranked_all)}
            rec = {
                "tick": tick,
                "wall": round(time.time(), 3),
                "rtt_ms": round(rtt_ms, 2),
                "fresh_collect": fresh,
                "rows": len(rows),
                "process_count": p["process_count"],
                "sampled_at_ms": p["sampled_at_ms"],
                "rows_with_read_bps": sum(1 for r in rows if r["io_read_bps"] is not None),
                "rows_with_write_bps": sum(1 for r in rows if r["io_write_bps"] is not None),
                "rows_with_both": sum(1 for r in rows
                                      if r["io_read_bps"] is not None
                                      and r["io_write_bps"] is not None),
                "rows_with_write_bps_total": len(ranked_all),
                "watched": {},
            }
            for pid, label in watch.items():
                row = next((r for r in rows if r["pid"] == pid), None)
                rec["watched"][label] = (
                    {"present": False} if row is None else {
                        "present": True,
                        "pid": pid,
                        "start_time_ms": row["start_time_ms"],
                        "read_bps": row["io_read_bps"],
                        "write_bps": row["io_write_bps"],
                        "write_rank": rank.get(pid),
                    })
            if "writer" in watch.values():
                cur = rec["watched"].get("writer", {}).get("write_bps")
                # A due IO pass replaces the retained rates wholesale, so the top
                # writer's cell moves exactly on the frames that carried a pass.
                rec["io_pass_frame"] = cur is not None and cur != prev_writer
                prev_writer = cur
            rec["top_write"] = [
                {"pid": r["pid"], "name": r["name"], "write_bps": r["io_write_bps"],
                 "read_bps": r["io_read_bps"]} for r in ranked_all[:5]]
            frames.append(rec)
            line = json.dumps(rec)
            print(line)
            if out:
                out.write(line + "\n")
                out.flush()
            time.sleep(max(0.0, args.interval - (time.monotonic() - t0)))
    finally:
        ws.close()
        if out:
            out.close()

    rtts = sorted(f["rtt_ms"] for f in frames)
    both = [f["rows_with_both"] for f in frames]
    writer_ranks = [f["watched"].get("writer", {}).get("write_rank") for f in frames
                    if f["watched"].get("writer", {}).get("present")]
    writer_ranks = [r for r in writer_ranks if isinstance(r, int)]
    summary = {
        "frames": len(frames),
        "interval_s": args.interval,
        "rows_avg": round(sum(f["rows"] for f in frames) / len(frames), 1) if frames else 0,
        "rows_with_both_min": min(both) if both else 0,
        "rows_with_both_max": max(both) if both else 0,
        "rtt_ms_p50": round(pct(rtts, 0.5), 2) if rtts else None,
        "rtt_ms_p95": round(pct(rtts, 0.95), 2) if rtts else None,
        "rtt_ms_max": round(rtts[-1], 2) if rtts else None,
        "pass_frames": [f["tick"] for f in frames if f.get("io_pass_frame")],
        "first_frame_with_rates": next((f["tick"] for f in frames if f["rows_with_both"]), None),
        "writer_rank_counts": {str(r): writer_ranks.count(r) for r in sorted(set(writer_ranks))},
        "writer_series": [f["watched"].get("writer", {}).get("write_bps") for f in frames],
    }
    print(json.dumps({"summary": summary}))
    return 0


if __name__ == "__main__":
    sys.exit(main())
