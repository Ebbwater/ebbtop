//! ebbtop: an authenticated readiness probe for the installers.
//!
//! `ebbtop-agent --probe <host:port> [--token-file <path>] [--timeout-ms N]`
//! opens one WebSocket connection to `/ws`, asks for metrics, and prints one
//! line: `probe: ok frames=N` on success (with a trailing ` legacy-carrier`
//! when only the legacy `?token=` fallback was accepted), or `probe: denied`
//! / `probe: failed: <reason>` and a nonzero exit. The installers run it after starting
//! the service, so "the unit is loaded" and "an authenticated client gets
//! data" are two separate facts they can both check.
//!
//! Why this is hand-written: the shipped agent binary must not grow a client
//! stack (that is `ebbtop-core`, deliberately a separate crate and not a
//! dependency of the agent). The handshake needs SHA-1 plus base64, and the
//! read needs one unmasked server frame, both of which are a few lines of
//! std-only code. Gzip frames are inflated with the `flate2` the agent
//! already links.
//!
//! The token is read from a file or `EBBTOP_TOKEN`, never from argv, and it
//! is sent as the `Authorization: Bearer` handshake header of a
//! loopback/TCP connection — exactly what the desktop client does since
//! Tier A. When that carrier is refused, one legacy retry sends it as
//! `?token=` instead, for an agent that predates the header carrier; the
//! retry is skipped when no token is set (the requests would be identical).
//! Nothing here prints the token.

use std::io::{Read, Write};
use std::net::TcpStream;
use std::time::Duration;

use flate2::read::GzDecoder;

/// The `--token-file` contract: one line holding the raw token, normally
/// `~/services/ebbtop-agent/ebbtop.token` (mode 0600).
///
/// `agent.env` is a different file. It carries `KEY=VALUE` lines, including
/// the `EBBTOP_TOKEN=` assignment, and the installer keeps it beside the token
/// file. Passing it here used to send the whole file as a WebSocket token and
/// return an opaque `HTTP/1.1 400 Bad Request`. Refuse it before any network
/// I/O and name the file the operator should have passed. Only the path is
/// echoed; token contents are never printed.
pub fn read_token_file(path: &str) -> Result<String, String> {
    let raw = std::fs::read_to_string(path)
        .map_err(|e| format!("cannot read --token-file {path}: {e}"))?;
    let meaningful: Vec<&str> = raw
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect();
    let env_like = meaningful.len() > 1
        || meaningful.iter().any(|line| {
            let Some((key, _)) = line.split_once('=') else {
                return false;
            };
            let key = key.trim();
            !key.is_empty() && key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        });
    if env_like {
        return Err(format!(
            "--token-file {path} looks like agent.env (KEY=VALUE lines), not a token file; pass ~/services/ebbtop-agent/ebbtop.token (one line containing only the token)"
        ));
    }
    Ok(raw.trim().to_string())
}

/// A probe result, as the installers and operators see it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProbeOutcome {
    /// The handshake completed and a metrics-shaped (or requested) frame came
    /// back. `body` is the reply text, which `--dump-*` prints.
    /// `legacy_carrier` is true only when the legacy `?token=` retry was the
    /// attempt that succeeded (the header carrier was refused first).
    Ok {
        frames: usize,
        body: String,
        legacy_carrier: bool,
    },
    /// The server accepted the TCP connection and closed the upgrade:
    /// a missing or wrong token.
    Denied,
    /// Anything else: refused connection, timeout, garbage.
    Failed(String),
}

impl ProbeOutcome {
    /// The line the installer parses. Always one line, never a token.
    pub fn line(&self) -> String {
        match self {
            ProbeOutcome::Ok {
                frames,
                legacy_carrier,
                ..
            } => format!(
                "probe: ok frames={frames}{}",
                if *legacy_carrier {
                    " legacy-carrier"
                } else {
                    ""
                }
            ),
            ProbeOutcome::Denied => "probe: denied".to_string(),
            ProbeOutcome::Failed(why) => format!("probe: failed: {why}"),
        }
    }
    /// What `--dump-*` prints: the reply body, or the ordinary status line.
    pub fn dumped(&self) -> String {
        match self {
            ProbeOutcome::Ok { body, .. } if !body.is_empty() => body.clone(),
            other => other.line(),
        }
    }
    /// Process exit code: 0 ok, 3 denied, 1 failed. Distinct so a script can
    /// tell "wrong token" from "not listening".
    pub fn exit_code(&self) -> i32 {
        match self {
            ProbeOutcome::Ok { .. } => 0,
            ProbeOutcome::Denied => 3,
            ProbeOutcome::Failed(_) => 1,
        }
    }
}

// ---------------------------------------------------------------- SHA-1

/// FIPS 180-4 SHA-1, over the handshake key only.
fn sha1(data: &[u8]) -> [u8; 20] {
    let mut h: [u32; 5] = [0x67452301, 0xEFCDAB89, 0x98BADCFE, 0x10325476, 0xC3D2E1F0];

    let mut msg = data.to_vec();
    let bit_len = (data.len() as u64) * 8;
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());

    let mut w = [0u32; 80];
    for chunk in msg.as_chunks::<64>().0 {
        for (i, word) in chunk.as_chunks::<4>().0.iter().enumerate() {
            w[i] = u32::from_be_bytes([word[0], word[1], word[2], word[3]]);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let (mut a, mut b, mut c, mut d, mut e) = (h[0], h[1], h[2], h[3], h[4]);
        for (i, wi) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | ((!b) & d), 0x5A827999u32),
                20..=39 => (b ^ c ^ d, 0x6ED9EBA1),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1BBCDC),
                _ => (b ^ c ^ d, 0xCA62C1D6),
            };
            let tmp = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(*wi);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = tmp;
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
    }

    let mut out = [0u8; 20];
    for (i, v) in h.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&v.to_be_bytes());
    }
    out
}

/// Standard base64 with padding, the alphabet the handshake uses.
fn base64(data: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in data.chunks(3) {
        let b = [
            chunk[0],
            *chunk.get(1).unwrap_or(&0),
            *chunk.get(2).unwrap_or(&0),
        ];
        let n = ((b[0] as u32) << 16) | ((b[1] as u32) << 8) | b[2] as u32;
        out.push(T[(n >> 18) as usize & 63] as char);
        out.push(T[(n >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 {
            T[(n >> 6) as usize & 63] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            T[n as usize & 63] as char
        } else {
            '='
        });
    }
    out
}

/// `Sec-WebSocket-Accept` for a client key, per RFC 6455 §4.2.2.
pub fn accept_key(client_key: &str) -> String {
    const GUID: &str = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11";
    base64(&sha1(format!("{client_key}{GUID}").as_bytes()))
}

// ------------------------------------------------------------ handshake

/// Everything the probe needs; the token is deliberately not `Debug`.
pub struct ProbeConfig {
    pub host: String,
    pub port: u16,
    pub token: Option<String>,
    pub timeout: Duration,
    /// When set, the probe sends this protocol request instead of
    /// `get_metrics` and prints the reply body verbatim. Native verification
    /// uses it to compare the agent's own numbers against `sysctl`, `vm_stat`
    /// and `df` without a second client implementation.
    pub request: Option<String>,
    /// Print the reply body to stdout instead of `probe: ok frames=N`.
    pub dump: bool,
}

impl std::fmt::Debug for ProbeConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProbeConfig")
            .field("host", &self.host)
            .field("port", &self.port)
            .field("token", &self.token.as_ref().map(|_| "<set>"))
            .field("timeout", &self.timeout)
            .finish()
    }
}

/// Parse `host:port`, accepting `[v6]:port` and a bare host.
pub fn split_host_port(s: &str) -> Result<(String, u16), String> {
    let (host, port) = if let Some(rest) = s.strip_prefix('[') {
        let (h, tail) = rest
            .split_once(']')
            .ok_or_else(|| format!("invalid address {s:?}: missing ']'"))?;
        (h.to_string(), tail.strip_prefix(':').unwrap_or(""))
    } else {
        match s.rsplit_once(':') {
            Some((h, p)) => (h.to_string(), p),
            None => (s.to_string(), ""),
        }
    };
    let port: u16 = port
        .parse()
        .map_err(|_| format!("invalid address {s:?}: no usable port"))?;
    if host.is_empty() {
        return Err(format!("invalid address {s:?}: empty host"));
    }
    Ok((host, port))
}

/// The fixed, well-formed handshake key: the response is checked against
/// it, so a wrong Accept header (a proxy, a different server) is a refusal.
const HANDSHAKE_KEY: &str = "dGhlIHNhbXBsZSBub25jZQ==";

fn handshake_with_path_and_auth(addr: &str, path: &str, auth: &str) -> String {
    format!(
        "GET {path} HTTP/1.1\r\n\
         Host: {addr}\r\n\
         Upgrade: websocket\r\n\
         Connection: Upgrade\r\n\
         Sec-WebSocket-Key: {HANDSHAKE_KEY}\r\n\
         Sec-WebSocket-Version: 13\r\n\
         {auth}\
         \r\n"
    )
}

/// The WebSocket upgrade request bytes for the header carrier. The token
/// travels in the `Authorization: Bearer` handshake header, never in the
/// request path.
/// A token containing CR/LF is refused before any network I/O: spliced raw
/// into a hand-written handshake it would be header injection, and the
/// refusal names no token material.
pub fn handshake_request(addr: &str, token: Option<&str>) -> Result<String, String> {
    let auth = match token.filter(|t| !t.is_empty()) {
        Some(t) => {
            if t.contains('\r') || t.contains('\n') {
                return Err(
                    "token contains a newline; refusing to send it in a handshake header".into(),
                );
            }
            format!("Authorization: Bearer {t}\r\n")
        }
        None => String::new(),
    };
    Ok(handshake_with_path_and_auth(addr, "/ws", &auth))
}

/// Minimal percent-encoding for a query value: unreserved bytes
/// (`A-Z a-z 0-9 - . _ ~`) pass through — tokens are 64-hex by contract, so
/// a normal token is unchanged — everything else becomes `%XX`. The agent's
/// query parser decodes it back, so no byte can smuggle a second query
/// parameter or fragment into the hand-written request line.
fn percent_encode_query_value(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for b in value.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// The legacy WebSocket upgrade request bytes, for an agent that predates
/// the header carrier: the token travels as `?token=` in the request path
/// and there is no `Authorization` header. A token containing CR/LF or a
/// space is refused before any network I/O, exactly as the header carrier
/// refuses a newline, and the refusal names no token material.
pub fn legacy_handshake_request(addr: &str, token: Option<&str>) -> Result<String, String> {
    let path = match token.filter(|t| !t.is_empty()) {
        Some(t) => {
            if t.contains('\r') || t.contains('\n') || t.contains(' ') {
                return Err(
                    "token contains whitespace; refusing to send it in a legacy query handshake"
                        .into(),
                );
            }
            format!("/ws?token={}", percent_encode_query_value(t))
        }
        None => "/ws".to_string(),
    };
    Ok(handshake_with_path_and_auth(addr, &path, ""))
}

/// One probe. Blocking; the caller runs it on a thread that does not serve
/// anything (the binary only reaches this from `--probe`).
///
/// The header carrier is tried first. On a denial only, one legacy retry
/// sends the token as `?token=` for an agent that predates the header
/// carrier, and a legacy success wins; when both are refused the outcome
/// stays [`ProbeOutcome::Denied`] (exit code 3). The retry is skipped when
/// no token is set, because the two requests would be identical.
pub fn run(cfg: &ProbeConfig) -> ProbeOutcome {
    let first = run_attempt(cfg, false);
    if !matches!(first, ProbeOutcome::Denied) {
        return first;
    }
    match cfg.token.as_deref() {
        Some(t) if !t.is_empty() => run_attempt(cfg, true),
        _ => first,
    }
}

/// One probe attempt on one carrier. Blocking, like [`run`].
fn run_attempt(cfg: &ProbeConfig, legacy_carrier: bool) -> ProbeOutcome {
    let addr = format!("{}:{}", cfg.host, cfg.port);
    let mut stream = match TcpStream::connect(&addr) {
        Ok(s) => s,
        Err(e) => return ProbeOutcome::Failed(format!("connect {addr}: {e}")),
    };
    let _ = stream.set_read_timeout(Some(cfg.timeout));
    let _ = stream.set_write_timeout(Some(cfg.timeout));

    // A fixed, well-formed key: the response is checked against it, so a
    // wrong Accept header (a proxy, a different server) is a refusal.
    let key = HANDSHAKE_KEY;
    let req = match if legacy_carrier {
        legacy_handshake_request(&addr, cfg.token.as_deref())
    } else {
        handshake_request(&addr, cfg.token.as_deref())
    } {
        Ok(r) => r,
        Err(e) => return ProbeOutcome::Failed(e),
    };
    if let Err(e) = stream.write_all(req.as_bytes()) {
        return ProbeOutcome::Failed(format!("write handshake: {e}"));
    }

    let mut buf: Vec<u8> = Vec::new();
    let mut chunk = [0u8; 1024];
    loop {
        match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
            Err(e) => return ProbeOutcome::Failed(format!("read handshake: {e}")),
        }
        if buf.windows(4).any(|w| w == b"\r\n\r\n") {
            break;
        }
        if buf.len() > 16 * 1024 {
            return ProbeOutcome::Failed("handshake response too large".into());
        }
    }
    let head_end = match buf.windows(4).position(|w| w == b"\r\n\r\n") {
        Some(p) => p + 4,
        None => return ProbeOutcome::Failed("no complete handshake response".into()),
    };
    let head = String::from_utf8_lossy(&buf[..head_end]).to_string();
    let status = head.lines().next().unwrap_or_default();

    if !status.contains(" 101 ") {
        // The agent refuses a bad or missing token by accepting the upgrade
        // and closing, so a non-101 status here is something else (a proxy,
        // a wrong port). A 4xx/5xx is still "the server said no".
        if status.contains(" 401 ") || status.contains(" 403 ") {
            return ProbeOutcome::Denied;
        }
        return ProbeOutcome::Failed(format!("unexpected handshake status: {status:?}"));
    }
    let accept = head
        .lines()
        .find_map(|l| {
            let (k, v) = l.split_once(':')?;
            k.trim()
                .eq_ignore_ascii_case("sec-websocket-accept")
                .then(|| v.trim().to_string())
        })
        .unwrap_or_default();
    if accept != accept_key(key) {
        return ProbeOutcome::Failed(format!(
            "handshake Accept {accept:?} does not match the request key"
        ));
    }

    // Ask for the requested frame, masked per RFC 6455 as a client must.
    let mask = [0x37u8, 0xfa, 0x21, 0x3d];
    let payload = cfg.request.as_deref().unwrap_or("get_metrics").as_bytes();
    if payload.len() > 125 {
        return ProbeOutcome::Failed("request too long for a single frame".into());
    }
    let mut frame = vec![0x81u8, 0x80 | payload.len() as u8];
    frame.extend_from_slice(&mask);
    frame.extend(payload.iter().enumerate().map(|(i, b)| b ^ mask[i % 4]));
    if let Err(e) = stream.write_all(&frame) {
        return ProbeOutcome::Failed(format!("write request: {e}"));
    }

    // Read one frame. Anything the agent sends back proves the token was
    // accepted; a close frame without a payload proves it was not.
    let mut pos = head_end;
    let mut frames = 0usize;
    loop {
        while buf.len() < pos + 2 {
            match stream.read(&mut chunk) {
                Ok(0) => return ProbeOutcome::Failed("connection closed before a reply".into()),
                Ok(n) => buf.extend_from_slice(&chunk[..n]),
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    return ProbeOutcome::Failed("timed out waiting for a reply".into());
                }
                Err(e) if e.kind() == std::io::ErrorKind::TimedOut => {
                    return ProbeOutcome::Failed("timed out waiting for a reply".into());
                }
                Err(e) => return ProbeOutcome::Failed(format!("read reply: {e}")),
            }
        }
        let opcode = buf[pos] & 0x0f;
        let masked = buf[pos + 1] & 0x80 != 0;
        let len0 = (buf[pos + 1] & 0x7f) as usize;
        let mut cursor = pos + 2;
        let len = match len0 {
            126 => {
                while buf.len() < cursor + 2 {
                    match stream.read(&mut chunk) {
                        Ok(0) => return ProbeOutcome::Failed("truncated frame".into()),
                        Ok(n) => buf.extend_from_slice(&chunk[..n]),
                        Err(e) => return ProbeOutcome::Failed(format!("read reply: {e}")),
                    }
                }
                let v = u16::from_be_bytes([buf[cursor], buf[cursor + 1]]) as usize;
                cursor += 2;
                v
            }
            127 => {
                while buf.len() < cursor + 8 {
                    match stream.read(&mut chunk) {
                        Ok(0) => return ProbeOutcome::Failed("truncated frame".into()),
                        Ok(n) => buf.extend_from_slice(&chunk[..n]),
                        Err(e) => return ProbeOutcome::Failed(format!("read reply: {e}")),
                    }
                }
                let mut b = [0u8; 8];
                b.copy_from_slice(&buf[cursor..cursor + 8]);
                cursor += 8;
                u64::from_be_bytes(b) as usize
            }
            n => n,
        };
        let mask_len = if masked { 4 } else { 0 };
        while buf.len() < cursor + mask_len + len {
            match stream.read(&mut chunk) {
                Ok(0) => return ProbeOutcome::Failed("truncated frame".into()),
                Ok(n) => buf.extend_from_slice(&chunk[..n]),
                Err(e) => return ProbeOutcome::Failed(format!("read reply: {e}")),
            }
        }
        let mask_key: Vec<u8> = buf[cursor..cursor + mask_len].to_vec();
        cursor += mask_len;
        let mut data = buf[cursor..cursor + len].to_vec();
        if masked {
            for (i, b) in data.iter_mut().enumerate() {
                *b ^= mask_key[i % 4];
            }
        }
        pos = cursor + len;

        match opcode {
            0x8 => {
                return if frames == 0 {
                    ProbeOutcome::Denied
                } else {
                    ProbeOutcome::Ok {
                        frames,
                        body: String::new(),
                        legacy_carrier,
                    }
                };
            }
            0x0..=0x2 => {
                // Only a metrics-shaped or `get_disks`/`get_processes` body
                // counts; an empty frame from some other server must not be
                // reported as a healthy agent. A process-detail or error reply
                // is also a real answer from this agent, so it counts too —
                // anything else is refused rather than assumed.
                let text = if opcode == 0x2 {
                    let mut out = String::new();
                    GzDecoder::new(&data[..])
                        .read_to_string(&mut out)
                        .map(|_| out)
                        .unwrap_or_default()
                } else {
                    String::from_utf8_lossy(&data).to_string()
                };
                let shaped = text.contains("sampled_at_ms")
                    || text.contains("\"error\"")
                    || text.contains("process_count")
                    || text.contains("\"total\"")
                    || text.contains("\"pid\"");
                if shaped {
                    frames += 1;
                    return ProbeOutcome::Ok {
                        frames,
                        body: text,
                        legacy_carrier,
                    };
                }
                return ProbeOutcome::Failed(
                    "a frame arrived but it was not a reply this agent produces".to_string(),
                );
            }
            _ => continue,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn token_file_accepts_a_single_line_token() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("ebbtop.token");
        std::fs::write(&p, "0123456789abcdef\n").unwrap();
        assert_eq!(
            read_token_file(p.to_str().unwrap()).unwrap(),
            "0123456789abcdef"
        );
    }

    #[test]
    fn token_file_names_ebbtop_token_when_given_agent_env() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("agent.env");
        std::fs::write(
            &p,
            "EBBTOP_BIND=203.0.113.9\nEBBTOP_TOKEN=secret-token-value\n",
        )
        .unwrap();
        let err = read_token_file(p.to_str().unwrap()).expect_err("must refuse agent.env");
        assert!(err.contains("agent.env"), "{err}");
        assert!(err.contains("ebbtop.token"), "{err}");
        assert!(!err.contains("secret-token-value"), "{err}");
    }

    /// The RFC 6455 §1.3 example, which is the one every implementation is
    /// checked against.
    #[test]
    fn accept_key_matches_rfc6455_example() {
        assert_eq!(
            accept_key("dGhlIHNhbXBsZSBub25jZQ=="),
            "s3pPLMBiTxaQ9kYGzzhZRbK+xOo="
        );
    }

    #[test]
    fn sha1_known_vectors() {
        let hex = |d: [u8; 20]| d.iter().map(|b| format!("{b:02x}")).collect::<String>();
        assert_eq!(hex(sha1(b"")), "da39a3ee5e6b4b0d3255bfef95601890afd80709");
        assert_eq!(
            hex(sha1(b"abc")),
            "a9993e364706816aba3e25717850c26c9cd0d89d"
        );
        assert_eq!(
            hex(sha1(b"The quick brown fox jumps over the lazy dog")),
            "2fd4e1c67a2d28fced849ee1bb76e7391b93eb12"
        );
    }

    #[test]
    fn base64_padding_and_alphabet() {
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b"foo"), "Zm9v");
        assert_eq!(base64(b"foob"), "Zm9vYg==");
    }

    #[test]
    fn handshake_request_carries_the_token_in_the_header_not_the_path() {
        let req = handshake_request("127.0.0.1:45976", Some("supersecret")).unwrap();
        assert!(req.starts_with("GET /ws HTTP/1.1\r\n"), "{req:?}");
        assert!(!req.contains("?token="), "{req:?}");
        assert!(
            req.contains("Authorization: Bearer supersecret\r\n"),
            "{req:?}"
        );
        assert!(req.ends_with("\r\n\r\n"), "{req:?}");

        for token in [None, Some("")] {
            let req = handshake_request("127.0.0.1:45976", token).unwrap();
            assert!(req.starts_with("GET /ws HTTP/1.1\r\n"), "{req:?}");
            assert!(!req.contains("Authorization"), "{req:?}");
        }

        // CR/LF in a token is header injection into a hand-written request:
        // refused before any I/O, and the refusal echoes no token material.
        let err = handshake_request("127.0.0.1:45976", Some("bad\r\nInjected: x"))
            .expect_err("CRLF token must be refused");
        assert!(!err.contains("bad"), "{err}");
        assert!(!err.contains("Injected"), "{err}");
    }

    #[test]
    fn legacy_handshake_request_carries_the_token_in_the_query_not_a_header() {
        let req = legacy_handshake_request("127.0.0.1:45976", Some("supersecret")).unwrap();
        assert!(
            req.starts_with("GET /ws?token=supersecret HTTP/1.1\r\n"),
            "{req:?}"
        );
        assert!(!req.contains("Authorization"), "{req:?}");
        assert!(req.ends_with("\r\n\r\n"), "{req:?}");

        // A normal 64-hex token passes through the encoder unchanged; query
        // delimiters in an unusual token are percent-encoded, never spliced.
        let hex64 = "0123456789abcdef".repeat(4);
        let req = legacy_handshake_request("127.0.0.1:45976", Some(&hex64)).unwrap();
        assert!(
            req.starts_with(&format!("GET /ws?token={hex64} HTTP/1.1\r\n")),
            "{req:?}"
        );
        let req = legacy_handshake_request("127.0.0.1:45976", Some("a&b=c#d")).unwrap();
        assert!(
            req.starts_with("GET /ws?token=a%26b%3Dc%23d HTTP/1.1\r\n"),
            "{req:?}"
        );

        for token in [None, Some("")] {
            let req = legacy_handshake_request("127.0.0.1:45976", token).unwrap();
            assert!(req.starts_with("GET /ws HTTP/1.1\r\n"), "{req:?}");
            assert!(!req.contains("Authorization"), "{req:?}");
            assert!(!req.contains("?token="), "{req:?}");
        }

        // CR/LF/space in a token would corrupt the hand-written request
        // line: refused before any I/O, with no token material echoed.
        for bad in [
            "bad\r\nInjected: x",
            "bad token",
            "bad\rtoken",
            "bad\ntoken",
        ] {
            let err = legacy_handshake_request("127.0.0.1:45976", Some(bad))
                .expect_err("whitespace token must be refused on the legacy path");
            assert!(!err.contains("bad"), "{err}");
            assert!(!err.contains("Injected"), "{err}");
        }
    }

    #[test]
    fn addresses_split() {
        assert_eq!(
            split_host_port("127.0.0.1:45976").unwrap(),
            ("127.0.0.1".into(), 45976)
        );
        assert_eq!(
            split_host_port("[::1]:45976").unwrap(),
            ("::1".into(), 45976)
        );
        assert!(split_host_port("127.0.0.1").is_err());
        assert!(split_host_port(":45976").is_err());
        assert!(split_host_port("host:notaport").is_err());
    }

    /// A fake agent for `run`: each attempt gets a 101 handshake, then either
    /// a Policy close frame (refusal, as the real agent sends) or — on the
    /// last attempt when `legacy_ok` — one metrics-shaped text frame. Returns
    /// the port and the thread yielding every handshake head it saw.
    fn fake_agent(attempts: usize, legacy_ok: bool) -> (u16, std::thread::JoinHandle<Vec<String>>) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            let mut heads: Vec<String> = Vec::new();
            for i in 0..attempts {
                let (mut stream, _) = listener.accept().unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(5)))
                    .unwrap();
                let mut buf: Vec<u8> = Vec::new();
                let mut chunk = [0u8; 1024];
                loop {
                    let n = stream.read(&mut chunk).unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    buf.extend_from_slice(&chunk[..n]);
                    if buf.windows(4).any(|w| w == b"\r\n\r\n") {
                        break;
                    }
                }
                heads.push(String::from_utf8_lossy(&buf).into_owned());
                let head = format!(
                    "HTTP/1.1 101 Switching Protocols\r\n\
                     Upgrade: websocket\r\n\
                     Connection: Upgrade\r\n\
                     Sec-WebSocket-Accept: {}\r\n\
                     \r\n",
                    accept_key(HANDSHAKE_KEY)
                );
                stream.write_all(head.as_bytes()).unwrap();
                if i + 1 == attempts && legacy_ok {
                    let payload = br#"{"sampled_at_ms":1}"#;
                    stream.write_all(&[0x81, payload.len() as u8]).unwrap();
                    stream.write_all(payload).unwrap();
                } else {
                    // Close frame, code 1008 (Policy), no reason.
                    stream.write_all(&[0x88, 0x02, 0x03, 0xf0]).unwrap();
                }
                // Drain the probe's request frame (and wait for its EOF)
                // before dropping the socket. Closing with unread data sends
                // an RST on Linux instead of a clean FIN, which can surface
                // as ECONNRESET on the probe's reply read and make the test
                // timing-flaky. The timeout bounds a probe that never closes.
                let _ = stream.set_read_timeout(Some(Duration::from_millis(500)));
                let mut drain = [0u8; 1024];
                loop {
                    match stream.read(&mut drain) {
                        Ok(0) => break,
                        Ok(_) => continue,
                        Err(_) => break,
                    }
                }
            }
            heads
        });
        (port, server)
    }

    fn fake_cfg(port: u16, token: Option<&str>) -> ProbeConfig {
        ProbeConfig {
            host: "127.0.0.1".into(),
            port,
            token: token.map(str::to_string),
            timeout: Duration::from_secs(2),
            request: None,
            dump: false,
        }
    }

    #[test]
    fn run_falls_back_to_the_legacy_carrier_after_a_header_denial() {
        let (port, server) = fake_agent(2, true);
        let outcome = run(&fake_cfg(port, Some("legacytoken")));
        assert_eq!(
            outcome,
            ProbeOutcome::Ok {
                frames: 1,
                body: r#"{"sampled_at_ms":1}"#.into(),
                legacy_carrier: true,
            }
        );
        assert_eq!(outcome.line(), "probe: ok frames=1 legacy-carrier");
        let heads = server.join().unwrap();
        assert_eq!(heads.len(), 2, "{heads:?}");
        assert!(heads[0].contains("Authorization: Bearer"), "{heads:?}");
        assert!(!heads[0].contains("?token="), "{heads:?}");
        assert!(
            heads[1].starts_with("GET /ws?token=legacytoken "),
            "{heads:?}"
        );
        assert!(!heads[1].contains("Authorization"), "{heads:?}");
    }

    #[test]
    fn run_stays_denied_when_both_carriers_are_refused() {
        let (port, server) = fake_agent(2, false);
        let outcome = run(&fake_cfg(port, Some("wrongtoken")));
        assert_eq!(outcome, ProbeOutcome::Denied);
        assert_eq!(outcome.exit_code(), 3);
        assert_eq!(server.join().unwrap().len(), 2);
    }

    #[test]
    fn run_does_not_retry_without_a_token() {
        let (port, server) = fake_agent(1, false);
        let outcome = run(&fake_cfg(port, None));
        assert_eq!(outcome, ProbeOutcome::Denied);
        let heads = server.join().unwrap();
        assert_eq!(
            heads.len(),
            1,
            "identical requests are not retried: {heads:?}"
        );
        assert!(heads[0].starts_with("GET /ws HTTP/1.1\r\n"), "{heads:?}");
    }

    #[test]
    fn probe_outcome_lines_and_codes() {
        let ok = |frames: usize| ProbeOutcome::Ok {
            frames,
            body: String::new(),
            legacy_carrier: false,
        };
        assert_eq!(ok(1).line(), "probe: ok frames=1");
        assert_eq!(ProbeOutcome::Denied.line(), "probe: denied");
        assert_eq!(ok(2).exit_code(), 0);
        assert_eq!(ProbeOutcome::Denied.exit_code(), 3);
        assert_eq!(ProbeOutcome::Failed("x".into()).exit_code(), 1);

        // A legacy-carrier success keeps the `probe: ok` prefix the installer
        // parsers key on and appends the carrier marker only.
        let legacy = ProbeOutcome::Ok {
            frames: 1,
            body: String::new(),
            legacy_carrier: true,
        };
        assert_eq!(legacy.line(), "probe: ok frames=1 legacy-carrier");
        assert_eq!(legacy.exit_code(), 0);
        assert_eq!(legacy.dumped(), "probe: ok frames=1 legacy-carrier");

        // --dump-* prints the reply body when there is one and the status line
        // otherwise, so a caller never gets an empty document instead of an
        // error.
        let with_body = ProbeOutcome::Ok {
            frames: 1,
            body: r#"{"sampled_at_ms":1,"mem_total":8}"#.into(),
            legacy_carrier: false,
        };
        assert_eq!(with_body.dumped(), r#"{"sampled_at_ms":1,"mem_total":8}"#);
        assert_eq!(ok(1).dumped(), "probe: ok frames=1");
        assert_eq!(ProbeOutcome::Denied.dumped(), "probe: denied");
        assert_eq!(
            ProbeOutcome::Failed("connect refused".into()).dumped(),
            "probe: failed: connect refused"
        );

        // A failure reason never carries a token, and the config's Debug
        // never prints one.
        let cfg = ProbeConfig {
            host: "127.0.0.1".into(),
            port: 1,
            token: Some("supersecret".into()),
            timeout: Duration::from_millis(10),
            request: Some("get_disks".into()),
            dump: true,
        };
        assert!(!format!("{cfg:?}").contains("supersecret"));
    }
}
