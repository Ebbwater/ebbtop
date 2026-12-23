//! ebbtop 0.5.1: `POST /agent-upgrade` over real HTTP.
//!
//! The router is the production one (`ebbtop_agent::server::router`) served on
//! an ephemeral loopback port, so the route table, the auth gate and the body
//! reader under test are the ones the agent runs. `systemd-run` and
//! `systemctl` are fakes placed on the child's `PATH`: the real argv is
//! recorded, so "exactly one transient unit, with this argv" is asserted
//! rather than assumed.
//!
//! The package builder here mirrors the one in `src/upgrade.rs`'s unit tests:
//! unit tests build archives in-crate, integration tests build them from
//! outside, and neither can share a module.

use std::io::Read;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ebbtop_agent::pairing::PairingStore;
use ebbtop_agent::server;
use ebbtop_agent::state::AppState;
use ebbtop_agent::upgrade::{self, UpgradeConfig};
use futures_util::{SinkExt, StreamExt};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::time::timeout;
use tokio_tungstenite::tungstenite::Message;

const TOKEN: &str = "operator-token-for-upgrade-tests";
const TARGET: &str = "0.5.9";
const PKG_SUMMED: [&str; 4] = [
    "BUILD",
    "ebbtop-agent",
    "ebbtop-agent.service",
    "THIRD-PARTY-NOTICES",
];

fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    h.update(bytes);
    h.finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<String>()
}

// ------------------------------------------------------------ package bytes

fn octal_field(value: u64, len: usize) -> Vec<u8> {
    let s = format!("{value:0width$o}", width = len - 1);
    let mut v = s.into_bytes();
    v.truncate(len - 1);
    v.push(0);
    v
}

fn tar_header(name: &str, size: usize, mode: u32) -> [u8; 512] {
    let mut b = [0u8; 512];
    b[..name.len()].copy_from_slice(name.as_bytes());
    b[100..108].copy_from_slice(&octal_field(mode as u64, 8));
    b[108..116].copy_from_slice(&octal_field(0, 8));
    b[116..124].copy_from_slice(&octal_field(0, 8));
    b[124..136].copy_from_slice(&octal_field(size as u64, 12));
    b[136..148].copy_from_slice(&octal_field(0, 12));
    b[156] = b'0';
    b[257..263].copy_from_slice(b"ustar\0");
    b[263..265].copy_from_slice(b"00");
    for slot in &mut b[148..156] {
        *slot = b' ';
    }
    let sum: u64 = b.iter().map(|x| *x as u64).sum();
    b[148..156].copy_from_slice(format!("{sum:06o}\0 ").as_bytes());
    b
}

fn make_tar(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut out = Vec::new();
    for (name, data) in entries {
        out.extend_from_slice(&tar_header(name, data.len(), 0o644));
        out.extend_from_slice(data);
        let pad = (512 - (data.len() % 512)) % 512;
        out.extend(std::iter::repeat_n(0u8, pad));
    }
    out.extend(std::iter::repeat_n(0u8, 1024));
    out
}

fn gzip(bytes: &[u8]) -> Vec<u8> {
    use std::io::Write;
    let mut enc = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    enc.write_all(bytes).unwrap();
    enc.finish().unwrap()
}

/// A package the packaged installer would accept. `notices_filler` pads
/// `THIRD-PARTY-NOTICES` with incompressible bytes, which is how a request
/// body can exceed 2 MB without ceasing to be a valid package.
struct Pkg {
    members: Vec<(String, Vec<u8>)>,
}

impl Pkg {
    fn new(version: &str, notices_filler: usize) -> Self {
        let notices = if notices_filler == 0 {
            b"third party notices\n".to_vec()
        } else {
            pseudo_random(notices_filler)
        };
        let mut members: Vec<(String, Vec<u8>)> = vec![
            (
                "BUILD".into(),
                format!("commit=7410726\nversion={version}\n").into_bytes(),
            ),
            ("ebbtop-agent".into(), b"\x7fELF fake agent binary".to_vec()),
            (
                "ebbtop-agent.service".into(),
                b"[Service]\nExecStart=%h/services/ebbtop-agent/bin/ebbtop-agent --port 45976\n"
                    .to_vec(),
            ),
            ("THIRD-PARTY-NOTICES".into(), notices),
            ("install-agent.sh".into(), b"#!/bin/sh\nexit 0\n".to_vec()),
        ];
        let sums = sums_for(&members);
        members.push(("SHA256SUMS".into(), sums.into_bytes()));
        Self { members }
    }

    fn with(mut self, name: &str, data: Vec<u8>) -> Self {
        if let Some(slot) = self.members.iter_mut().find(|(n, _)| n == name) {
            slot.1 = data;
        } else {
            self.members.push((name.to_string(), data));
        }
        self
    }

    /// The uncompressed tar stream.
    fn tar(&self) -> Vec<u8> {
        let entries: Vec<(&str, &[u8])> = self
            .members
            .iter()
            .map(|(n, d)| (n.as_str(), d.as_slice()))
            .collect();
        make_tar(&entries)
    }

    fn bytes(&self) -> Vec<u8> {
        gzip(&self.tar())
    }
}

fn sums_for(members: &[(String, Vec<u8>)]) -> String {
    let mut sums = String::new();
    for (name, data) in members {
        if PKG_SUMMED.contains(&name.as_str()) {
            sums.push_str(&format!("{}  {}\n", sha256_hex(data), name));
        }
    }
    sums
}

/// Deterministic, incompressible bytes: a plain LCG. gzip cannot shrink it,
/// so the request body is as large as the member.
fn pseudo_random(len: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(len);
    let mut state: u64 = 0x2545_F491_4F6C_DD1D;
    while out.len() < len {
        state = state
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        out.extend_from_slice(&state.to_le_bytes());
    }
    out.truncate(len);
    out
}

// ---------------------------------------------------------------- harness

/// What the fake user manager answers. Each class the endpoint must separate
/// has one variant.
#[derive(Clone, Copy, PartialEq, Eq)]
enum ManagerFake {
    /// A reachable, new-enough manager.
    Ready,
    /// No user manager at all (capability).
    Unavailable,
    /// Policy refused the request (capability/policy).
    Policy,
    /// The manager is reachable but an operational property read fails.
    Operational,
}

#[derive(Clone, Copy)]
struct Opts {
    enabled: bool,
    platform_supported: bool,
    fail_unit_start: bool,
    /// The transient unit blocks until `release` appears, which lets a test
    /// read the `202` JSON while the start is still in flight.
    block_unit_start: bool,
    manager: ManagerFake,
    /// `systemctl show` fails: the supervisor state cannot be established.
    state_unknown: bool,
    /// The upgrade unit is masked by an operator (policy).
    state_masked: bool,
    /// The operator token is also a paired credential.
    overlap_operator: bool,
}

impl Default for Opts {
    fn default() -> Self {
        Self {
            enabled: true,
            platform_supported: true,
            fail_unit_start: false,
            block_unit_start: false,
            manager: ManagerFake::Ready,
            state_unknown: false,
            state_masked: false,
            overlap_operator: false,
        }
    }
}

struct Harness {
    _dir: tempfile::TempDir,
    state: AppState,
    addr: SocketAddr,
    /// The operator token this harness serves (differs from [`TOKEN`] in the
    /// overlap case).
    token: String,
    run_log: PathBuf,
    systemctl_log: PathBuf,
    unit_active_marker: PathBuf,
    start_marker: PathBuf,
    release_marker: PathBuf,
}

fn write_exec(path: &Path, body: &str) {
    use std::io::Write;
    let mut f = std::fs::File::create(path).unwrap();
    f.write_all(body.as_bytes()).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
}

async fn start_with(opts: Opts) -> Harness {
    let dir = tempfile::tempdir().unwrap();
    // The agent's state directory is private to its user; a temp dir under a
    // group-writable parent can inherit a group ACL, so pin 0700. Custody runs
    // over this directory, and a group-writable one is refused on purpose.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    let tools = dir.path().join("bin");
    std::fs::create_dir_all(&tools).unwrap();
    let run_log = dir.path().join("systemd-run.argv");
    let systemctl_log = dir.path().join("systemctl.argv");
    let marker = dir.path().join("unit-active");
    let start_marker = dir.path().join("unit-started");
    let release_marker = dir.path().join("unit-release");

    // systemd-run: every invocation appends one line per argv element, then a
    // `===` terminator, so the number of invocations and each exact argv are
    // both recoverable. `block_unit_start` records the start and waits for the
    // test to release it.
    let run_body = if opts.block_unit_start {
        format!(
            "#!/bin/sh\n{{ for a in \"$@\"; do printf '%s\\n' \"$a\"; done; printf '===\\n'; }} >> {log}\n: > {started}\nwhile [ ! -e {release} ]; do sleep 0.02; done\nexit 0\n",
            log = run_log.display(),
            started = start_marker.display(),
            release = release_marker.display()
        )
    } else if opts.fail_unit_start {
        format!(
            "#!/bin/sh\n{{ for a in \"$@\"; do printf '%s\\n' \"$a\"; done; printf '===\\n'; }} >> {log}\nprintf '%s\\n' 'Failed to start transient service unit: Job failed' >&2\nexit 1\n",
            log = run_log.display()
        )
    } else {
        format!(
            "#!/bin/sh\n{{ for a in \"$@\"; do printf '%s\\n' \"$a\"; done; printf '===\\n'; }} >> {log}\nexit 0\n",
            log = run_log.display()
        )
    };
    write_exec(&tools.join("systemd-run"), &run_body);

    // systemctl answers the two read-only probes the endpoint makes: the
    // manager property read and the supervisor state.
    let probe = match opts.manager {
        ManagerFake::Ready => "printf '259.9-0ubuntu0.1\\n'; exit 0".to_string(),
        ManagerFake::Unavailable => {
            "printf 'Failed to connect to bus: No medium found\\n' >&2; exit 1".to_string()
        }
        ManagerFake::Policy => "printf 'Access denied\\n' >&2; exit 1".to_string(),
        ManagerFake::Operational => {
            "printf 'Failed to get properties: Connection timed out\\n' >&2; exit 1".to_string()
        }
    };
    let state_cmd = if opts.state_unknown {
        "exit 1".to_string()
    } else if opts.state_masked {
        "printf 'LoadState=masked\\nActiveState=inactive\\n'\nexit 0".to_string()
    } else {
        format!(
            "[ -e {marker} ] && {{ printf 'LoadState=loaded\\nActiveState=active\\n'; exit 0; }}\nprintf 'LoadState=not-found\\nActiveState=inactive\\n'\nexit 0",
            marker = marker.display()
        )
    };
    write_exec(
        &tools.join("systemctl"),
        &format!(
            "#!/bin/sh\n{{ for a in \"$@\"; do printf '%s\\n' \"$a\"; done; printf '===\\n'; }} >> {log}\ncase \"$*\" in\n  *--property=Version*) {probe} ;;\n  *--property=ActiveState*) {state_cmd} ;;\nesac\nexit 2\n",
            log = systemctl_log.display()
        ),
    );

    // A credential configured in both stores: issue first, then use the same
    // value as the operator token.
    let token = if opts.overlap_operator {
        PairingStore::new(dir.path())
            .issue(Some("laptop"))
            .unwrap()
            .token
    } else {
        TOKEN.to_string()
    };

    let mut state = AppState::with_pairing_dir(dir.path());
    state.auth_token = Some(token.clone());
    state.upgrade = UpgradeConfig {
        enabled: opts.enabled,
        platform_supported: opts.platform_supported,
        state_dir: dir.path().to_path_buf(),
        tool_path: Some(tools),
        events: Arc::new(Mutex::new(Vec::new())),
    };

    let app = server::router(state.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(
            listener,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await;
    });

    Harness {
        _dir: dir,
        state,
        addr,
        token,
        run_log,
        systemctl_log,
        unit_active_marker: marker,
        start_marker,
        release_marker,
    }
}

async fn start() -> Harness {
    start_with(Opts::default()).await
}

fn blocks(log: &Path) -> Vec<Vec<String>> {
    let Ok(text) = std::fs::read_to_string(log) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut current: Vec<String> = Vec::new();
    for line in text.lines() {
        if line == "===" {
            out.push(std::mem::take(&mut current));
        } else {
            current.push(line.to_string());
        }
    }
    out
}

fn updates_dir(h: &Harness) -> PathBuf {
    h.state.upgrade.updates_dir()
}

fn updates_entries(h: &Harness) -> Vec<String> {
    match std::fs::read_dir(updates_dir(h)) {
        Ok(rd) => rd
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().to_string())
            .collect(),
        Err(_) => Vec::new(),
    }
}

fn events(h: &Harness) -> Vec<String> {
    h.state.upgrade.events_snapshot()
}

/// One `POST /agent-upgrade`. The body is streamed in chunks while a reader
/// half drains the response, so a refusal that stops reading the body early
/// (403 before upload) cannot deadlock the test.
async fn post(
    h: &Harness,
    auth: Option<&str>,
    version: Option<&str>,
    sha: Option<&str>,
    body: &[u8],
) -> (u16, String) {
    post_to(h, "/agent-upgrade", auth, version, sha, body).await
}

async fn post_to(
    h: &Harness,
    path: &str,
    auth: Option<&str>,
    version: Option<&str>,
    sha: Option<&str>,
    body: &[u8],
) -> (u16, String) {
    let mut head = format!(
        "POST {path} HTTP/1.0\r\nHost: test\r\nContent-Length: {}\r\n",
        body.len()
    );
    if let Some(a) = auth {
        head.push_str(&format!("Authorization: {a}\r\n"));
    }
    if let Some(v) = version {
        head.push_str(&format!("X-Ebbtop-Target-Version: {v}\r\n"));
    }
    if let Some(s) = sha {
        head.push_str(&format!("X-Ebbtop-Sha256: {s}\r\n"));
    }
    head.push_str("\r\n");

    let mut stream = TcpStream::connect(h.addr).await.unwrap();
    stream.write_all(head.as_bytes()).await.unwrap();
    let (mut rd, mut wr) = stream.into_split();
    let reader = tokio::spawn(async move {
        let mut out = Vec::new();
        let _ = rd.read_to_end(&mut out).await;
        out
    });
    let mut written = 0usize;
    while written < body.len() {
        let end = (written + 65536).min(body.len());
        if wr.write_all(&body[written..end]).await.is_err() {
            break;
        }
        written = end;
    }
    // The write half stays open until the response has been read: hyper
    // cancels an in-flight request when the client half-closes the
    // connection, so an early FIN would drop the handler mid-way.
    let out = timeout(Duration::from_secs(30), reader)
        .await
        .expect("response timed out")
        .unwrap();
    let _ = wr.shutdown().await;
    let text = String::from_utf8_lossy(&out).to_string();
    let (head, bodytxt) = text.split_once("\r\n\r\n").unwrap_or((text.as_str(), ""));
    let status = head
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|c| c.parse::<u16>().ok())
        .unwrap_or(0);
    (status, bodytxt.to_string())
}

fn bearer() -> String {
    format!("Bearer {TOKEN}")
}

// ------------------------------------------------------------------- auth

#[tokio::test]
async fn no_authorization_header_is_400_and_starts_nothing() {
    let h = start().await;
    let pkg = Pkg::new(TARGET, 0).bytes();
    let (status, body) = post(&h, None, Some(TARGET), Some(&sha256_hex(&pkg)), &pkg).await;
    assert_eq!(status, 400, "body: {body}");
    assert!(body.contains("missing or malformed header"), "{body}");
    assert!(blocks(&h.run_log).is_empty(), "no unit may be started");
    assert!(updates_entries(&h).is_empty(), "nothing may be written");
    let ev = events(&h);
    assert_eq!(ev.len(), 1, "{ev:?}");
    assert!(ev[0].contains("refused 400"), "{ev:?}");
}

#[tokio::test]
async fn a_wrong_token_is_403_operator_token_required() {
    let h = start().await;
    let pkg = Pkg::new(TARGET, 0).bytes();
    let (status, body) = post(
        &h,
        Some("Bearer definitely-not-the-operator-token"),
        Some(TARGET),
        Some(&sha256_hex(&pkg)),
        &pkg,
    )
    .await;
    assert_eq!(status, 403, "body: {body}");
    assert!(body.contains("operator token required"), "{body}");
    assert!(blocks(&h.run_log).is_empty());
    assert!(updates_entries(&h).is_empty());
    let ev = events(&h);
    assert_eq!(ev.len(), 1, "{ev:?}");
    // The presented token never reaches the journal.
    assert!(
        !ev[0].contains("definitely-not-the-operator-token"),
        "{ev:?}"
    );
}

#[tokio::test]
async fn a_token_in_the_query_string_is_not_accepted() {
    let h = start().await;
    let pkg = Pkg::new(TARGET, 0).bytes();
    let (status, body) = post_to(
        &h,
        &format!("/agent-upgrade?token={TOKEN}"),
        None,
        Some(TARGET),
        Some(&sha256_hex(&pkg)),
        &pkg,
    )
    .await;
    assert_eq!(status, 400, "body: {body}");
    assert!(body.contains("missing or malformed header"), "{body}");
    assert!(blocks(&h.run_log).is_empty());
    assert!(updates_entries(&h).is_empty());
    let ev = events(&h);
    assert!(!ev[0].contains(TOKEN), "the query token must not be logged");
}

#[tokio::test]
async fn a_pair_token_is_403_read_only_scope() {
    let h = start().await;
    let rec = h.state.pairing.issue(Some("laptop")).unwrap();
    let pkg = Pkg::new(TARGET, 0).bytes();
    let (status, body) = post(
        &h,
        Some(&format!("Bearer {}", rec.token)),
        Some(TARGET),
        Some(&sha256_hex(&pkg)),
        &pkg,
    )
    .await;
    assert_eq!(status, 403, "body: {body}");
    assert!(body.contains("read-only token scope"), "{body}");
    assert!(blocks(&h.run_log).is_empty());
    assert!(updates_entries(&h).is_empty());
    let ev = events(&h);
    assert_eq!(ev.len(), 1, "{ev:?}");
    assert!(ev[0].contains("read-only token scope"), "{ev:?}");
    assert!(!ev[0].contains(&rec.token), "the token must not be logged");
}

/// A1: the same credential configured in `agent.env` and in `clients.json`.
/// The general WebSocket gate still gives the operator match priority; this
/// endpoint must refuse the overlap, because an enrolled read-only identity
/// must not reach full scope here.
#[tokio::test]
async fn a_credential_present_in_both_stores_is_403_read_only_scope() {
    let h = start_with(Opts {
        overlap_operator: true,
        ..Opts::default()
    })
    .await;
    let pkg = Pkg::new(TARGET, 0).bytes();

    let (status, body) = post(
        &h,
        Some(&format!("Bearer {}", h.token)),
        Some(TARGET),
        Some(&sha256_hex(&pkg)),
        &pkg,
    )
    .await;
    assert_eq!(status, 403, "body: {body}");
    assert!(body.contains("read-only token scope"), "{body}");
    assert!(
        blocks(&h.run_log).is_empty(),
        "no unit for an overlap token"
    );
    assert!(updates_entries(&h).is_empty());
    let ev = events(&h);
    assert_eq!(ev.len(), 1, "{ev:?}");
    assert!(ev[0].contains("code=read-only-scope"), "{ev:?}");
    assert!(!ev[0].contains(&h.token), "the token must not be logged");

    // A token that matches neither store is still a distinct refusal.
    let (status, body) = post(
        &h,
        Some("Bearer not-in-either-store"),
        Some(TARGET),
        Some(&sha256_hex(&pkg)),
        &pkg,
    )
    .await;
    assert_eq!(status, 403, "body: {body}");
    assert!(body.contains("operator token required"), "{body}");
}

// --------------------------------------------------------------- precedence

#[tokio::test]
async fn an_unsupported_platform_is_501() {
    // The macOS shape: no transient unit, whatever the flag says.
    let h = start_with(Opts {
        platform_supported: false,
        ..Opts::default()
    })
    .await;
    let pkg = Pkg::new(TARGET, 0).bytes();
    let (status, body) = post(
        &h,
        Some(&bearer()),
        Some(TARGET),
        Some(&sha256_hex(&pkg)),
        &pkg,
    )
    .await;
    assert_eq!(status, 501, "body: {body}");
    assert!(body.contains("unsupported platform"), "{body}");
    assert!(blocks(&h.run_log).is_empty());
    assert!(updates_entries(&h).is_empty());
    let ev = events(&h);
    assert_eq!(ev.len(), 1, "{ev:?}");
    assert!(ev[0].contains("refused 501"), "{ev:?}");
}

/// Pinned precedence: platform (501) before the opt-in flag (403). A host that
/// is both non-Linux and disabled answers 501, which is what the client's
/// fallback path needs.
#[tokio::test]
async fn platform_501_precedes_the_disabled_flag() {
    let h = start_with(Opts {
        platform_supported: false,
        enabled: false,
        ..Opts::default()
    })
    .await;
    let pkg = Pkg::new(TARGET, 0).bytes();
    let (status, body) = post(
        &h,
        Some(&bearer()),
        Some(TARGET),
        Some(&sha256_hex(&pkg)),
        &pkg,
    )
    .await;
    assert_eq!(status, 501, "platform wins over the flag: {body}");
    assert!(body.contains("unsupported platform"), "{body}");
}

#[tokio::test]
async fn the_flag_off_is_403_disabled_and_writes_nothing() {
    let h = start_with(Opts {
        enabled: false,
        ..Opts::default()
    })
    .await;
    let pkg = Pkg::new(TARGET, 0).bytes();
    let (status, body) = post(
        &h,
        Some(&bearer()),
        Some(TARGET),
        Some(&sha256_hex(&pkg)),
        &pkg,
    )
    .await;
    assert_eq!(status, 403, "body: {body}");
    assert!(body.contains("remote upgrade disabled"), "{body}");
    assert!(
        blocks(&h.run_log).is_empty(),
        "no unit when the flag is off"
    );
    assert!(
        updates_entries(&h).is_empty(),
        "no file left in updates/: {:?}",
        updates_entries(&h)
    );
    assert!(
        !updates_dir(&h).exists(),
        "the endpoint must not create updates/"
    );
    let ev = events(&h);
    assert_eq!(ev.len(), 1, "{ev:?}");
    assert!(ev[0].contains("403"), "{ev:?}");
    assert!(ev[0].contains("remote upgrade disabled"), "{ev:?}");
}

#[tokio::test]
async fn malformed_headers_are_400() {
    let h = start().await;
    let pkg = Pkg::new(TARGET, 0).bytes();
    let sha = sha256_hex(&pkg);

    // No version header.
    let (status, body) = post(&h, Some(&bearer()), None, Some(&sha), &pkg).await;
    assert_eq!(status, 400, "body: {body}");
    // No sha header.
    let (status, body) = post(&h, Some(&bearer()), Some(TARGET), None, &pkg).await;
    assert_eq!(status, 400, "body: {body}");
    // A prerelease target is outside the stable domain.
    let (status, body) = post(&h, Some(&bearer()), Some("0.5.9-rc.1"), Some(&sha), &pkg).await;
    assert_eq!(status, 400, "body: {body}");
    // A five-component target is outside the stable domain.
    let (status, body) = post(&h, Some(&bearer()), Some("0.5.9.0.1"), Some(&sha), &pkg).await;
    assert_eq!(status, 400, "body: {body}");
    // A one-component target is outside the stable domain.
    let (status, body) = post(&h, Some(&bearer()), Some("6"), Some(&sha), &pkg).await;
    assert_eq!(status, 400, "body: {body}");
    // A sha that is not 64 lowercase hex.
    let (status, body) = post(&h, Some(&bearer()), Some(TARGET), Some("abc"), &pkg).await;
    assert_eq!(status, 400, "body: {body}");
    // A non-Bearer scheme.
    let (status, body) = post(&h, Some("Basic Zm9v"), Some(TARGET), Some(&sha), &pkg).await;
    assert_eq!(status, 400, "body: {body}");

    assert!(blocks(&h.run_log).is_empty());
    assert!(updates_entries(&h).is_empty());
    assert_eq!(events(&h).len(), 7, "one journal line per refusal");
}

// ---------------------------------------------------------------- admission

#[tokio::test]
async fn the_operator_token_accepts_a_valid_package_and_starts_one_unit() {
    let h = start().await;
    // A previous run's staged tree is pruned, not appended to. It is created
    // 0700 inside a 0700 updates/, as the agent always creates them.
    std::fs::create_dir_all(updates_dir(&h).join("staging-0.5.0-old")).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for dir in [updates_dir(&h), updates_dir(&h).join("staging-0.5.0-old")] {
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        }
    }
    let pkg = Pkg::new(TARGET, 0).bytes();
    let sha = sha256_hex(&pkg);
    let (status, body) = post(&h, Some(&bearer()), Some(TARGET), Some(&sha), &pkg).await;
    assert_eq!(status, 202, "body: {body}");

    let reply: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(reply["to_version"], TARGET);
    assert_eq!(reply["from_version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(reply["sha256"], sha);
    assert_eq!(reply["unit"], upgrade::UNIT);

    // Exactly one transient unit, with the proven argv: no timer, no shell.
    let calls = blocks(&h.run_log);
    assert_eq!(calls.len(), 1, "exactly one systemd-run: {calls:?}");
    let staging = updates_dir(&h).join(format!("staging-{TARGET}-{sha}"));
    let installer = staging.join("install-agent.sh");
    assert_eq!(
        calls[0],
        vec![
            "--user".to_string(),
            format!("--unit={}", upgrade::UNIT),
            "--collect".to_string(),
            installer.display().to_string(),
            "--update".to_string(),
            "--prebuilt".to_string(),
        ]
    );

    // What is left is the verified package the unit runs, plus at most one
    // previous tree: no archive is ever on disk.
    let left = updates_entries(&h);
    assert!(
        left.contains(&format!("staging-{TARGET}-{sha}")),
        "{left:?}"
    );
    assert!(
        left.len() <= upgrade::MAX_UPDATE_ENTRIES,
        "pruned to the newest entries: {left:?}"
    );
    assert!(
        !left.iter().any(|n| n.ends_with(".tar.gz")),
        "no archive on disk: {left:?}"
    );
    assert!(installer.exists(), "the unit runs the staged installer");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&installer).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o755, "install-agent.sh must be executable");
    }
    for member in upgrade::PKG_MEMBERS {
        assert!(staging.join(member).exists(), "{member} was not staged");
    }

    // One accept line, carrying the sha256 and both versions.
    let ev = events(&h);
    assert_eq!(ev.len(), 1, "{ev:?}");
    assert!(ev[0].contains(&sha), "{ev:?}");
    assert!(
        ev[0].contains(&format!("from={}", env!("CARGO_PKG_VERSION"))),
        "{ev:?}"
    );
    assert!(ev[0].contains(&format!("to={TARGET}")), "{ev:?}");
}

/// A3: the handoff is an event, not a delay. With the unit start held open,
/// the client must already have the complete `202` JSON, and that start must
/// be what ends the body.
#[tokio::test]
async fn the_202_json_reaches_the_client_before_the_unit_starts() {
    let h = start_with(Opts {
        block_unit_start: true,
        ..Opts::default()
    })
    .await;
    let pkg = Pkg::new(TARGET, 0).bytes();
    let sha = sha256_hex(&pkg);

    let head = format!(
        "POST /agent-upgrade HTTP/1.1\r\nHost: test\r\nConnection: close\r\nContent-Length: {}\r\nAuthorization: {}\r\nX-Ebbtop-Target-Version: {TARGET}\r\nX-Ebbtop-Sha256: {sha}\r\n\r\n",
        pkg.len(),
        bearer()
    );
    let mut stream = TcpStream::connect(h.addr).await.unwrap();
    stream.write_all(head.as_bytes()).await.unwrap();
    stream.write_all(&pkg).await.unwrap();

    // Read until the JSON object has arrived. The body is chunked, so the
    // status line, the headers and the first chunk all arrive first.
    let mut seen = Vec::new();
    let mut status = 0u16;
    timeout(Duration::from_secs(10), async {
        let mut chunk = [0u8; 4096];
        loop {
            let n = stream.read(&mut chunk).await.unwrap();
            assert!(n > 0, "connection closed before the reply");
            seen.extend_from_slice(&chunk[..n]);
            let text = String::from_utf8_lossy(&seen).to_string();
            if status == 0
                && let Some(line) = text.lines().next()
            {
                status = line
                    .split_whitespace()
                    .nth(1)
                    .and_then(|c| c.parse::<u16>().ok())
                    .unwrap_or(0);
            }
            if text.contains("\"to_version\"") && text.contains('}') {
                break;
            }
        }
    })
    .await
    .expect("the 202 JSON must arrive while the start is still blocked");

    let text = String::from_utf8_lossy(&seen).to_string();
    assert_eq!(status, 202, "{text}");
    assert!(text.contains(&sha), "{text}");
    assert!(
        !text.contains("\r\n0\r\n\r\n"),
        "the body must not end before the unit start: {text}"
    );

    // The start was triggered by that handoff and is now waiting for us.
    let mut waited = Duration::ZERO;
    while !h.start_marker.exists() && waited < Duration::from_secs(10) {
        tokio::time::sleep(Duration::from_millis(20)).await;
        waited += Duration::from_millis(20);
    }
    assert!(
        h.start_marker.exists(),
        "the unit start follows the response handoff"
    );

    // Releasing it ends the body; exactly one unit was started.
    std::fs::write(&h.release_marker, b"go").unwrap();
    let mut rest = Vec::new();
    timeout(Duration::from_secs(10), stream.read_to_end(&mut rest))
        .await
        .expect("the body must end after the start")
        .unwrap();
    assert_eq!(blocks(&h.run_log).len(), 1);
    assert_eq!(events(&h).len(), 1, "{:?}", events(&h));
}

#[tokio::test]
async fn a_second_request_is_409_while_the_upgrade_unit_is_active() {
    let h = start().await;
    let pkg = Pkg::new(TARGET, 0).bytes();
    let sha = sha256_hex(&pkg);
    let (status, body) = post(&h, Some(&bearer()), Some(TARGET), Some(&sha), &pkg).await;
    assert_eq!(status, 202, "body: {body}");

    // The supervisor now reports the unit as active (or activating).
    std::fs::write(&h.unit_active_marker, b"active").unwrap();
    let before = updates_entries(&h);
    let (status, body) = post(&h, Some(&bearer()), Some(TARGET), Some(&sha), &pkg).await;
    assert_eq!(status, 409, "body: {body}");
    assert!(body.contains("upgrade already in progress"), "{body}");
    assert_eq!(blocks(&h.run_log).len(), 1, "no second unit");
    assert_eq!(updates_entries(&h), before, "nothing new written");
    // The state probe is a read of the unit, not a timer guess.
    assert!(
        blocks(&h.systemctl_log).iter().any(|call| call
            == &vec![
                "--user".to_string(),
                "show".to_string(),
                "--property=ActiveState".to_string(),
                "--property=LoadState".to_string(),
                upgrade::UNIT_SERVICE.to_string(),
            ]),
        "{:?}",
        blocks(&h.systemctl_log)
    );
    let ev = events(&h);
    assert_eq!(ev.len(), 2, "{ev:?}");
    assert!(ev[1].contains("refused 409"), "{ev:?}");
    assert!(ev[1].contains("code=busy"), "{ev:?}");

    // The name is reusable once the unit is gone (`--collect` drops it), so a
    // later upgrade is not blocked by a leftover unit.
    std::fs::remove_file(&h.unit_active_marker).unwrap();
    let next = Pkg::new("0.6.0", 0).bytes();
    let (status, body) = post(
        &h,
        Some(&bearer()),
        Some("0.6.0"),
        Some(&sha256_hex(&next)),
        &next,
    )
    .await;
    assert_eq!(status, 202, "body: {body}");
    assert_eq!(blocks(&h.run_log).len(), 2, "the second unit starts");
}

/// A3: an unknown supervisor state is a refusal, and it is not the same
/// refusal as "a unit is active".
#[tokio::test]
async fn a_second_request_is_409_while_the_supervisor_state_is_unknown() {
    let h = start_with(Opts {
        state_unknown: true,
        ..Opts::default()
    })
    .await;
    let pkg = Pkg::new(TARGET, 0).bytes();
    let (status, body) = post(
        &h,
        Some(&bearer()),
        Some(TARGET),
        Some(&sha256_hex(&pkg)),
        &pkg,
    )
    .await;
    assert_eq!(status, 409, "body: {body}");
    assert!(body.contains("upgrade state unknown"), "{body}");
    assert!(blocks(&h.run_log).is_empty(), "no unit on an unknown state");
    assert!(updates_entries(&h).is_empty());
    let ev = events(&h);
    assert_eq!(ev.len(), 1, "{ev:?}");
    assert!(ev[0].contains("code=state-unknown"), "{ev:?}");
}

/// A3: a masked upgrade unit is an operator's policy decision, so it is
/// unsupported (`501`) before a byte of the body is read, not a start failure.
#[tokio::test]
async fn a_masked_upgrade_unit_is_501_before_the_body() {
    let h = start_with(Opts {
        state_masked: true,
        ..Opts::default()
    })
    .await;
    let pkg = Pkg::new(TARGET, 0).bytes();
    let (status, body) = post(
        &h,
        Some(&bearer()),
        Some(TARGET),
        Some(&sha256_hex(&pkg)),
        &pkg,
    )
    .await;
    assert_eq!(status, 501, "body: {body}");
    assert!(body.contains("unsupported manager"), "{body}");
    assert!(blocks(&h.run_log).is_empty(), "no unit");
    assert!(updates_entries(&h).is_empty(), "nothing staged");
    let ev = events(&h);
    assert_eq!(ev.len(), 1, "{ev:?}");
    assert!(ev[0].contains("code=manager-policy-refused"), "{ev:?}");
}

/// A3: the request lock is a refusal, never a queue. While another request
/// holds it, this one is answered immediately.
#[tokio::test]
async fn a_concurrent_request_is_refused_not_queued() {
    let h = start().await;
    let held = h.state.upgrade_lock.clone().lock_owned().await;
    let pkg = Pkg::new(TARGET, 0).bytes();
    let (status, body) = post(
        &h,
        Some(&bearer()),
        Some(TARGET),
        Some(&sha256_hex(&pkg)),
        &pkg,
    )
    .await;
    assert_eq!(status, 409, "body: {body}");
    assert!(body.contains("upgrade already in progress"), "{body}");
    assert!(blocks(&h.run_log).is_empty());
    assert!(updates_entries(&h).is_empty());
    drop(held);

    let ev = events(&h);
    assert_eq!(ev.len(), 1, "{ev:?}");
    assert!(ev[0].contains("code=busy"), "{ev:?}");
}

#[tokio::test]
async fn a_same_version_target_is_409_and_writes_nothing() {
    let h = start().await;
    let running = env!("CARGO_PKG_VERSION");
    let pkg = Pkg::new(running, 0).bytes();
    let (status, body) = post(
        &h,
        Some(&bearer()),
        Some(running),
        Some(&sha256_hex(&pkg)),
        &pkg,
    )
    .await;
    assert_eq!(status, 409, "body: {body}");
    assert!(body.contains("target version is not newer"), "{body}");
    assert!(blocks(&h.run_log).is_empty());
    assert!(updates_entries(&h).is_empty(), "nothing written");
    let ev = events(&h);
    assert_eq!(ev.len(), 1, "{ev:?}");
}

#[tokio::test]
async fn an_older_target_is_409() {
    let h = start().await;
    let pkg = Pkg::new("0.0.9", 0).bytes();
    let (status, body) = post(
        &h,
        Some(&bearer()),
        Some("0.0.9"),
        Some(&sha256_hex(&pkg)),
        &pkg,
    )
    .await;
    assert_eq!(status, 409, "body: {body}");
    assert!(body.contains("target version is not newer"), "{body}");
    assert!(blocks(&h.run_log).is_empty());
    assert!(updates_entries(&h).is_empty());
}

// ------------------------------------------------------- manager refusals

/// A4, capability class: no user manager answers, so the client falls back to
/// the notice (`501`).
#[tokio::test]
async fn a_manager_without_a_user_session_is_501_unsupported_manager() {
    let h = start_with(Opts {
        manager: ManagerFake::Unavailable,
        ..Opts::default()
    })
    .await;
    let pkg = Pkg::new(TARGET, 0).bytes();
    let (status, body) = post(
        &h,
        Some(&bearer()),
        Some(TARGET),
        Some(&sha256_hex(&pkg)),
        &pkg,
    )
    .await;
    assert_eq!(status, 501, "body: {body}");
    assert!(body.contains("unsupported manager"), "{body}");
    assert!(blocks(&h.run_log).is_empty(), "no unit");
    assert!(updates_entries(&h).is_empty(), "nothing staged");
    let ev = events(&h);
    assert_eq!(ev.len(), 1, "{ev:?}");
    assert!(ev[0].contains("code=manager-not-available"), "{ev:?}");
}

/// A4, policy class: the manager refused the job, still unsupported (`501`).
#[tokio::test]
async fn a_policy_refusal_is_501_unsupported_manager() {
    let h = start_with(Opts {
        manager: ManagerFake::Policy,
        ..Opts::default()
    })
    .await;
    let pkg = Pkg::new(TARGET, 0).bytes();
    let (status, body) = post(
        &h,
        Some(&bearer()),
        Some(TARGET),
        Some(&sha256_hex(&pkg)),
        &pkg,
    )
    .await;
    assert_eq!(status, 501, "body: {body}");
    assert!(body.contains("unsupported manager"), "{body}");
    assert!(blocks(&h.run_log).is_empty());
    let ev = events(&h);
    assert!(ev[0].contains("code=manager-policy-refused"), "{ev:?}");
}

/// A4, operational class: the manager is reachable but the read fails, so the
/// failure stays retryable (`500`).
#[tokio::test]
async fn an_operational_manager_failure_is_500() {
    let h = start_with(Opts {
        manager: ManagerFake::Operational,
        ..Opts::default()
    })
    .await;
    let pkg = Pkg::new(TARGET, 0).bytes();
    let (status, body) = post(
        &h,
        Some(&bearer()),
        Some(TARGET),
        Some(&sha256_hex(&pkg)),
        &pkg,
    )
    .await;
    assert_eq!(status, 500, "body: {body}");
    assert!(body.contains("upgrade unit did not start"), "{body}");
    assert!(blocks(&h.run_log).is_empty());
    let ev = events(&h);
    assert_eq!(ev.len(), 1, "{ev:?}");
    assert!(ev[0].contains("code=manager-start-failed"), "{ev:?}");
}

/// A start that fails after the reply cannot rewrite the `202` already handed
/// to the transport. It is journalled with its allowlisted code, and the body
/// ends with an error so a chunked client reads a transport failure (the `500`
/// disposition) instead of waiting out its watch window. No child output
/// reaches the journal.
#[tokio::test]
async fn a_unit_that_fails_to_start_after_the_reply_is_journalled() {
    let h = start_with(Opts {
        fail_unit_start: true,
        ..Opts::default()
    })
    .await;
    let pkg = Pkg::new(TARGET, 0).bytes();
    let (status, body) = post(
        &h,
        Some(&bearer()),
        Some(TARGET),
        Some(&sha256_hex(&pkg)),
        &pkg,
    )
    .await;
    assert_eq!(status, 202, "the reply precedes the start: {body}");
    assert_eq!(blocks(&h.run_log).len(), 1, "exactly one invocation");
    let ev = events(&h);
    assert_eq!(ev.len(), 2, "{ev:?}");
    assert!(ev[1].contains("status=500"), "{ev:?}");
    assert!(ev[1].contains("code=manager-start-failed"), "{ev:?}");
    assert!(
        !ev[1].contains("Failed to start transient"),
        "child output must never be journalled: {ev:?}"
    );
    // The refused start leaves no staged tree behind.
    assert!(
        updates_entries(&h).is_empty(),
        "a failed start cleans up: {:?}",
        updates_entries(&h)
    );
}

// --------------------------------------------------------------- refusals

#[tokio::test]
async fn a_body_that_does_not_match_the_header_hash_is_422_and_leaves_nothing() {
    let h = start().await;
    let pkg = Pkg::new(TARGET, 0).bytes();
    let (status, body) = post(
        &h,
        Some(&bearer()),
        Some(TARGET),
        Some(&sha256_hex(b"some other bytes")),
        &pkg,
    )
    .await;
    assert_eq!(status, 422, "body: {body}");
    assert!(body.contains("sha256 mismatch"), "{body}");
    assert!(blocks(&h.run_log).is_empty());
    assert!(
        updates_entries(&h).is_empty(),
        "a refused upload leaves no file: {:?}",
        updates_entries(&h)
    );
    let ev = events(&h);
    assert_eq!(ev.len(), 1, "{ev:?}");
}

#[tokio::test]
async fn a_tampered_member_set_is_422_and_starts_no_unit() {
    let h = start().await;
    let pkg = Pkg::new(TARGET, 0)
        .with("extra-note.txt", b"unexpected".to_vec())
        .bytes();
    let (status, body) = post(
        &h,
        Some(&bearer()),
        Some(TARGET),
        Some(&sha256_hex(&pkg)),
        &pkg,
    )
    .await;
    assert_eq!(status, 422, "body: {body}");
    assert!(body.contains("archive refused: member set"), "{body}");
    assert!(blocks(&h.run_log).is_empty());
    assert!(updates_entries(&h).is_empty());
}

#[tokio::test]
async fn a_path_member_is_422() {
    let h = start().await;
    let pkg = Pkg::new(TARGET, 0)
        .with("etc/ebbtop-agent", b"x".to_vec())
        .bytes();
    let (status, body) = post(
        &h,
        Some(&bearer()),
        Some(TARGET),
        Some(&sha256_hex(&pkg)),
        &pkg,
    )
    .await;
    assert_eq!(status, 422, "body: {body}");
    assert!(body.contains("archive refused: path member"), "{body}");
    assert!(blocks(&h.run_log).is_empty());
    assert!(updates_entries(&h).is_empty());
}

#[tokio::test]
async fn a_build_version_disagreeing_with_the_header_is_422() {
    let h = start().await;
    // Internally consistent, but it says 0.5.8 while the header says 0.5.9.
    let pkg = Pkg::new("0.5.8", 0).bytes();
    let (status, body) = post(
        &h,
        Some(&bearer()),
        Some(TARGET),
        Some(&sha256_hex(&pkg)),
        &pkg,
    )
    .await;
    assert_eq!(status, 422, "body: {body}");
    assert!(body.contains("archive refused: BUILD version"), "{body}");
    assert!(blocks(&h.run_log).is_empty());
    assert!(updates_entries(&h).is_empty());
}

#[tokio::test]
async fn a_bad_inner_sums_is_422() {
    let h = start().await;
    let pkg = Pkg::new(TARGET, 0)
        .with(
            "SHA256SUMS",
            format!("{}  BUILD\n", "0".repeat(64)).into_bytes(),
        )
        .bytes();
    let (status, body) = post(
        &h,
        Some(&bearer()),
        Some(TARGET),
        Some(&sha256_hex(&pkg)),
        &pkg,
    )
    .await;
    assert_eq!(status, 422, "body: {body}");
    assert!(body.contains("archive refused: inner sums"), "{body}");
    assert!(blocks(&h.run_log).is_empty());
}

/// A2: the tar framing is completed, not stopped at the first zero record.
#[tokio::test]
async fn an_archive_without_the_end_of_archive_record_is_422_framing() {
    let h = start().await;
    let mut tar = Pkg::new(TARGET, 0).tar();
    tar.truncate(tar.len() - 1024);
    let pkg = gzip(&tar);
    let (status, body) = post(
        &h,
        Some(&bearer()),
        Some(TARGET),
        Some(&sha256_hex(&pkg)),
        &pkg,
    )
    .await;
    assert_eq!(status, 422, "body: {body}");
    assert!(body.contains("archive refused: framing"), "{body}");
    assert!(blocks(&h.run_log).is_empty());
    assert!(updates_entries(&h).is_empty());
}

/// A2: the zero padding after the end-of-archive record is bounded. The
/// published shape still passes over the real route; one byte past the cap is
/// `422 framing` and stages nothing.
#[tokio::test]
async fn padding_beyond_the_framing_cap_is_422_and_published_padding_is_accepted() {
    let h = start().await;

    // The published shape: GNU tar pads to a 10240-byte record.
    let mut tar = Pkg::new(TARGET, 0).tar();
    let padded = tar.len().div_ceil(10240) * 10240;
    tar.extend(std::iter::repeat_n(0u8, padded - tar.len()));
    let pkg = gzip(&tar);
    let (status, body) = post(
        &h,
        Some(&bearer()),
        Some(TARGET),
        Some(&sha256_hex(&pkg)),
        &pkg,
    )
    .await;
    assert_eq!(status, 202, "body: {body}");
    assert_eq!(blocks(&h.run_log).len(), 1, "exactly one unit");

    // One zero byte past the cap is not framing.
    let mut tar = Pkg::new(TARGET, 0).tar();
    tar.extend(std::iter::repeat_n(
        0u8,
        upgrade::MAX_FRAMING_PADDING as usize + 1,
    ));
    let pkg = gzip(&tar);
    let staged_before = updates_entries(&h);
    let (status, body) = post(
        &h,
        Some(&bearer()),
        Some(TARGET),
        Some(&sha256_hex(&pkg)),
        &pkg,
    )
    .await;
    assert_eq!(status, 422, "body: {body}");
    assert!(body.contains("archive refused: framing"), "{body}");
    assert_eq!(blocks(&h.run_log).len(), 1, "no second unit");
    assert_eq!(
        updates_entries(&h),
        staged_before,
        "a refused archive stages nothing"
    );
}

// ----------------------------------------------------------- body handling

#[tokio::test]
async fn a_three_megabyte_package_is_accepted() {
    let h = start().await;
    // 3 MiB of incompressible filler keeps the request body over axum's 2 MB
    // extractor default, which this route must not apply.
    let pkg = Pkg::new(TARGET, 3 * 1024 * 1024).bytes();
    assert!(pkg.len() > 3 * 1024 * 1024 - 1024, "body {}", pkg.len());
    let (status, body) = post(
        &h,
        Some(&bearer()),
        Some(TARGET),
        Some(&sha256_hex(&pkg)),
        &pkg,
    )
    .await;
    assert_eq!(status, 202, "body: {body}");
    assert_eq!(blocks(&h.run_log).len(), 1);
}

#[tokio::test]
async fn an_oversized_body_is_413() {
    let h = start().await;
    let body = vec![b'A'; upgrade::MAX_ARCHIVE_BYTES + 1024 * 1024];
    let (status, text) = post(
        &h,
        Some(&bearer()),
        Some(TARGET),
        Some(&"0".repeat(64)),
        &body,
    )
    .await;
    assert_eq!(status, 413, "body: {text}");
    assert!(text.contains("package too large"), "{text}");
    assert!(blocks(&h.run_log).is_empty());
    assert!(
        updates_entries(&h).is_empty(),
        "nothing is written for an oversized body: {:?}",
        updates_entries(&h)
    );
}

/// A3: a body that breaks while still under the cap is a broken upload (400),
/// not an oversized package (413).
#[tokio::test]
async fn a_body_that_breaks_below_the_cap_is_400_not_413() {
    let h = start().await;
    // Declare more than we send, then half-close: the reader sees EOF mid-body.
    let head = format!(
        "POST /agent-upgrade HTTP/1.0\r\nHost: test\r\nContent-Length: 4096\r\nAuthorization: {}\r\nX-Ebbtop-Target-Version: {TARGET}\r\nX-Ebbtop-Sha256: {}\r\n\r\n",
        bearer(),
        "0".repeat(64)
    );
    let mut stream = TcpStream::connect(h.addr).await.unwrap();
    stream.write_all(head.as_bytes()).await.unwrap();
    stream.write_all(&[0u8; 128]).await.unwrap();
    stream.shutdown().await.unwrap();

    let mut out = Vec::new();
    let _ = timeout(Duration::from_secs(10), stream.read_to_end(&mut out)).await;
    let text = String::from_utf8_lossy(&out).to_string();
    let status = text
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|c| c.parse::<u16>().ok())
        .unwrap_or(0);
    assert_eq!(status, 400, "body: {text}");
    assert!(text.contains("incomplete request body"), "{text}");
    assert!(blocks(&h.run_log).is_empty());
    assert!(updates_entries(&h).is_empty());
}

// ------------------------------------------------------------ real archive

/// Verify a genuine release tarball, not one this test suite built.
///
/// Ignored by default because it needs a published asset on disk; run it as
/// part of release acceptance:
///
/// ```text
/// EBBTOP_REAL_PKG=/path/ebbtop-agent-linux-x86_64.tar.gz \
/// EBBTOP_REAL_PKG_VERSION=0.5.0 \
///   cargo test -p ebbtop-agent --test agent_upgrade_http -- --ignored
/// ```
///
/// The archive must be one the packaged installer accepts: exactly the six
/// members, `SHA256SUMS` over the four payload members, complete tar framing,
/// and a `BUILD` whose `version=` line names that version.
#[test]
#[ignore = "needs a real published asset: set EBBTOP_REAL_PKG and EBBTOP_REAL_PKG_VERSION"]
fn a_real_release_tarball_verifies_and_stages() {
    let Ok(pkg) = std::env::var("EBBTOP_REAL_PKG") else {
        panic!("set EBBTOP_REAL_PKG to a published ebbtop-agent-linux-x86_64.tar.gz");
    };
    let version = std::env::var("EBBTOP_REAL_PKG_VERSION")
        .expect("set EBBTOP_REAL_PKG_VERSION to the version inside that archive");
    let bytes = std::fs::read(&pkg).unwrap_or_else(|e| panic!("{pkg} unreadable: {e}"));
    let dir = tempfile::tempdir().unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    let updates = dir.path().join("updates");
    let staging = updates.join("staging");
    let mut tree = upgrade::stage(&bytes, dir.path(), &staging, &version)
        .unwrap_or_else(|e| panic!("{pkg} refused: {e:?}"));
    for member in upgrade::PKG_MEMBERS {
        let path = staging.join(member);
        assert!(path.exists(), "{member} was not staged");
        assert!(path.metadata().unwrap().len() > 0, "{member} is empty");
    }
    let build = std::fs::read_to_string(staging.join("BUILD")).unwrap();
    assert!(
        build.lines().any(|l| l == format!("version={version}")),
        "BUILD: {build}"
    );
    tree.disarm();
}

#[tokio::test]
async fn metrics_carry_the_host_arch() {
    let h = start().await;
    let mut req = tokio_tungstenite::tungstenite::client::IntoClientRequest::into_client_request(
        format!("ws://{}/ws", h.addr),
    )
    .unwrap();
    req.headers_mut()
        .insert("Authorization", format!("Bearer {TOKEN}").parse().unwrap());
    let (mut ws, _) = tokio_tungstenite::connect_async(req).await.unwrap();
    ws.send(Message::Text("get_metrics".into())).await.unwrap();
    let frame = timeout(Duration::from_secs(10), ws.next())
        .await
        .expect("no metrics reply")
        .expect("stream ended")
        .expect("ws error");
    let text = match frame {
        Message::Text(t) => t,
        Message::Binary(b) => {
            let mut dec = flate2::read::GzDecoder::new(&b[..]);
            let mut s = String::new();
            dec.read_to_string(&mut s).unwrap();
            s
        }
        other => panic!("unexpected frame {other:?}"),
    };
    let v: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(
        v["arch"].as_str(),
        Some(std::env::consts::ARCH),
        "the additive arch field must carry the host architecture: {text}"
    );
}
