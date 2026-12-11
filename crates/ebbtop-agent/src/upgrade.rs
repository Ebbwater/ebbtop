//! ebbtop 0.5.1: the pushed agent upgrade (`POST /agent-upgrade`).
//!
//! The client downloads the release tarball, checks it against the release
//! `SHA256SUMS`, and POSTs it here. This module is the host side of that
//! push, and it is deliberately narrow:
//!
//! * the operator token is the only credential; a `/pair` token is refused;
//! * the endpoint is off unless `EBBTOP_ALLOW_REMOTE_UPGRADE=1` is in the
//!   agent's environment (`agent.env` on Linux, `--env-file` on macOS);
//! * the bytes are written to `<state>/updates/<version>-<sha256>.tar.gz`
//!   (mode 600) while being hashed, and refused unless the hash matches the
//!   header, the archive is the Linux package with exactly the members the
//!   bootstrap wrapper accepts, its own `SHA256SUMS` verifies those members,
//!   and its `BUILD` `version=` equals the header and is newer than the
//!   running agent;
//! * the swap is **not** reimplemented here. One transient user unit runs
//!   the packaged `install-agent.sh --update --prebuilt`, which already
//!   stages, version-checks, probes the binary on loopback, probes the unit,
//!   swaps, restarts and restores on failure.
//!
//! `--on-active=2` makes that a transient *timer*: the HTTP reply flushes
//! before the agent stops, and the unit lives outside the agent's control
//! group, so the installer survives the agent being stopped. That nested
//! invocation was proven on the reference host under the packaged hardening
//! (`NoNewPrivileges`, `MemoryDenyWriteExecute`, `RestrictSUIDSGID`,
//! `RestrictRealtime`).
//!
//! Everything here is journalled exactly once per request: the accept line
//! carries the sha256 and both versions, and every refusal line carries its
//! status and named reason. No line ever contains the token.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};

use axum::body::Body;
use axum::http::{HeaderMap, header};
use futures_util::StreamExt;
use sha2::{Digest, Sha256};

use crate::secret;
use crate::state::{AppState, AuthScope};

/// Path of the pushed-upgrade endpoint, beside `/ws`, `/healthz` and `/pair`.
pub const UPGRADE_PATH: &str = "/agent-upgrade";

/// `X-Ebbtop-Target-Version: 0.5.1` (a leading `v` is accepted and stripped).
pub const HEADER_VERSION: &str = "x-ebbtop-target-version";
/// `X-Ebbtop-Sha256: <64 lowercase hex>`: the sha256 of the body, byte for
/// byte, as published in the release `SHA256SUMS`.
pub const HEADER_SHA256: &str = "x-ebbtop-sha256";

/// Cap on the pushed body. The v0.5.0 Linux asset is 2,657,408 bytes, so
/// axum's 2 MB default would refuse a real package.
pub const MAX_ARCHIVE_BYTES: usize = 16 * 1024 * 1024;
/// Cap on the expanded archive, so a gzip bomb cannot fill the state
/// directory before the member set is checked.
pub const MAX_UNPACKED_BYTES: u64 = 64 * 1024 * 1024;

/// Exactly the members `deploy/bootstrap/ebbtop-install.sh` and
/// `deploy/install-agent.sh` accept for the Linux package.
pub const PKG_MEMBERS: [&str; 6] = [
    "BUILD",
    "SHA256SUMS",
    "ebbtop-agent",
    "ebbtop-agent.service",
    "install-agent.sh",
    "THIRD-PARTY-NOTICES",
];
/// The members the package's own `SHA256SUMS` must cover, as
/// `deploy/install-agent.sh` (`PKG_SUMMED`) requires.
pub const PKG_SUMMED: [&str; 4] = [
    "BUILD",
    "ebbtop-agent",
    "ebbtop-agent.service",
    "THIRD-PARTY-NOTICES",
];

/// The transient unit name. It must not collide with the agent's own unit:
/// a unit inside the agent's control group would be stopped with the agent.
pub const UNIT: &str = "ebbtop-agent-upgrade";
/// The timer `systemd-run --on-active` creates beside the service of the
/// same name; both are probed when deciding whether an upgrade is in flight.
pub const UNIT_TIMER: &str = "ebbtop-agent-upgrade.timer";
pub const UNIT_SERVICE: &str = "ebbtop-agent-upgrade.service";
/// Seconds between `202` and the installer starting. Long enough for the
/// response to reach the client, short enough for the client's reconnect
/// window (180 s) to be comfortably met.
pub const UNIT_DELAY_SECS: u32 = 2;

/// Subdirectory of the agent state directory that holds the pushed archive
/// (while it is being verified) and the staged package the unit runs.
pub const UPDATES_DIR: &str = "updates";
/// Entries kept under `updates/`; older staged packages are pruned. The
/// pushed archive itself is deleted once its content is staged and verified,
/// so `updates/` normally holds one staging directory.
pub const MAX_UPDATE_ENTRIES: usize = 2;
/// Journal lines kept in memory for tests and diagnostics.
const MAX_EVENTS: usize = 64;

/// Outcome of one accepted push (`202`).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct Accepted {
    pub from_version: String,
    pub to_version: String,
    pub sha256: String,
    pub unit: String,
}

/// One refused push. `status()` and `reason()` are the wire values; the
/// spec's table names 400, 403, 409, 413, 422, 500 and 501.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refusal {
    /// No `Authorization` header, a non-Bearer scheme, or an empty token.
    BadHeader,
    /// `EBBTOP_ALLOW_REMOTE_UPGRADE` is unset or not `1`.
    Disabled,
    /// The presented token is a `/pair` token (`read_only` scope).
    ReadOnly,
    /// The presented token matched nothing.
    NotOperator,
    /// The target is not newer than the running agent. Nothing is written.
    NotNewer,
    /// A transient upgrade unit is already active.
    Busy,
    /// Body over [`MAX_ARCHIVE_BYTES`].
    TooLarge,
    /// The archive itself was refused: member set, path member, inner sums,
    /// expanded size, BUILD version, or a body/header sha256 mismatch.
    Archive(&'static str),
    /// The state directory could not be written.
    Staging,
    /// `systemd-run` refused to start the unit; the message is its stderr.
    UnitStart(String),
    /// No transient unit exists on this platform (macOS).
    UnsupportedPlatform,
}

impl Refusal {
    pub fn status(&self) -> u16 {
        match self {
            Refusal::BadHeader => 400,
            Refusal::Disabled | Refusal::ReadOnly | Refusal::NotOperator => 403,
            Refusal::NotNewer | Refusal::Busy => 409,
            Refusal::TooLarge => 413,
            Refusal::Archive(_) => 422,
            Refusal::Staging | Refusal::UnitStart(_) => 500,
            Refusal::UnsupportedPlatform => 501,
        }
    }

    /// Stable, token-free explanation for the client.
    pub fn reason(&self) -> String {
        match self {
            Refusal::BadHeader => "missing or malformed header".into(),
            Refusal::Disabled => "remote upgrade disabled".into(),
            Refusal::ReadOnly => "read-only token scope".into(),
            Refusal::NotOperator => "operator token required".into(),
            Refusal::NotNewer => "target version is not newer".into(),
            Refusal::Busy => "upgrade already in progress".into(),
            Refusal::TooLarge => "package too large".into(),
            Refusal::Archive(why) => format!("archive refused: {why}"),
            Refusal::Staging => "staging failed".into(),
            Refusal::UnitStart(_) => "upgrade unit did not start".into(),
            Refusal::UnsupportedPlatform => "unsupported platform".into(),
        }
    }
}

/// What the endpoint needs to know, resolved once at startup (and replaced
/// wholesale in tests). The token is not part of it: the endpoint uses the
/// same `AppState::authenticate` the WebSocket path uses.
#[derive(Debug, Clone)]
pub struct UpgradeConfig {
    /// `EBBTOP_ALLOW_REMOTE_UPGRADE=1`. Anything else, including unset, is off.
    pub enabled: bool,
    /// Linux only: the transient user unit is the only start mechanism.
    pub platform_supported: bool,
    /// Where `updates/` lives (the agent state directory).
    pub state_dir: PathBuf,
    /// Directory prepended to `PATH` for `systemd-run`/`systemctl`. Production
    /// leaves this `None` and inherits the service's `PATH`; the tests point
    /// it at a directory of fakes so the argv can be asserted without a
    /// systemd user manager.
    pub tool_path: Option<PathBuf>,
    /// Every journal line this endpoint emitted, oldest first (bounded).
    pub events: Arc<Mutex<Vec<String>>>,
}

impl UpgradeConfig {
    /// Resolve the gate from the agent's environment. `agent.env` is applied
    /// by systemd's `EnvironmentFile=` on Linux and by `--env-file` on macOS,
    /// so both reach the process environment before this runs.
    pub fn from_env(state_dir: impl Into<PathBuf>) -> Self {
        let enabled = gate_enabled(std::env::var("EBBTOP_ALLOW_REMOTE_UPGRADE").ok().as_deref());
        Self {
            enabled,
            platform_supported: cfg!(target_os = "linux"),
            state_dir: state_dir.into(),
            tool_path: None,
            events: Arc::new(Mutex::new(Vec::new())),
        }
    }

    /// Journal one line. Under systemd stdout/stderr is the journal; the
    /// in-memory copy is what the tests assert on. A line never carries a
    /// token, and every line here is one request outcome.
    pub fn journal(&self, line: &str) {
        eprintln!("ebbtop-agent: agent-upgrade: {line}");
        if let Ok(mut events) = self.events.lock() {
            if events.len() >= MAX_EVENTS {
                events.remove(0);
            }
            events.push(line.to_string());
        }
    }

    /// The journal lines emitted so far (tests and diagnostics).
    pub fn events_snapshot(&self) -> Vec<String> {
        self.events.lock().map(|e| e.clone()).unwrap_or_default()
    }

    pub fn updates_dir(&self) -> PathBuf {
        self.state_dir.join(UPDATES_DIR)
    }
}

/// The gate is exactly `1`: unset, empty, `0`, `true` and anything else keep
/// the endpoint disabled. A typo therefore leaves the host read-only.
pub fn gate_enabled(value: Option<&str>) -> bool {
    value.map(str::trim) == Some("1")
}

/// `X-Ebbtop-Target-Version` → the version string used in the file name and
/// compared with `BUILD`. A leading `v` is accepted (the release tag carries
/// one); the value must be dotted numeric so it cannot escape the `updates/`
/// directory as a path component.
pub fn normalize_version(raw: &str) -> Option<String> {
    let s = raw.trim();
    let s = s.strip_prefix('v').unwrap_or(s);
    if s.is_empty() || s.len() > 32 {
        return None;
    }
    let mut digits = 0usize;
    for (i, c) in s.char_indices() {
        match c {
            '0'..='9' => digits += 1,
            '.' => {
                if digits == 0 || digits > 9 {
                    return None;
                }
                digits = 0;
            }
            _ => return None,
        }
        // Guard the last component too: handled after the loop.
        if i > 32 {
            return None;
        }
    }
    if digits == 0 || digits > 9 {
        return None;
    }
    Some(s.to_string())
}

/// `X-Ebbtop-Sha256` → lowercase hex, exactly 64 characters. Uppercase is
/// refused rather than folded: `sha256sum` emits lowercase, and two spellings
/// of one digest would be two file names for one archive.
pub fn normalize_sha256(raw: &str) -> Option<String> {
    let s = raw.trim();
    if s.len() != 64 || !s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
        return None;
    }
    Some(s.to_string())
}

/// Dotted-numeric components, or `None` when the string is not one.
fn version_parts(v: &str) -> Option<Vec<u64>> {
    let mut out = Vec::new();
    for part in v.split('.') {
        if part.is_empty() || part.len() > 9 || !part.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        out.push(part.parse::<u64>().ok()?);
    }
    if out.is_empty() { None } else { Some(out) }
}

/// Is `target` strictly newer than `running`? An unparseable side is never
/// "newer", so a malformed header can never cause a downgrade.
pub fn is_newer(target: &str, running: &str) -> bool {
    match (version_parts(target), version_parts(running)) {
        (Some(mut t), Some(mut r)) => {
            let n = t.len().max(r.len());
            t.resize(n, 0);
            r.resize(n, 0);
            t > r
        }
        _ => false,
    }
}

/// sha256 of `bytes`, lowercase hex.
pub fn sha256_hex(bytes: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(bytes);
    secret::hex(h.finalize().as_slice())
}

// --------------------------------------------------------------- HTTP entry

/// Handle one `POST /agent-upgrade`. Journals exactly one line per request.
pub async fn run(state: &AppState, headers: &HeaderMap, body: Body) -> Result<Accepted, Refusal> {
    let outcome = run_inner(state, headers, body).await;
    match &outcome {
        Ok(a) => state.upgrade.journal(&format!(
            "accepted sha256={} from={} to={} unit={}",
            a.sha256, a.from_version, a.to_version, a.unit
        )),
        Err(r) => state.upgrade.journal(&journal_line(r)),
    }
    outcome
}

fn journal_line(r: &Refusal) -> String {
    match r {
        Refusal::UnitStart(detail) if !detail.is_empty() => {
            format!("refused {}: {} ({detail})", r.status(), r.reason())
        }
        _ => format!("refused {}: {}", r.status(), r.reason()),
    }
}

async fn run_inner(state: &AppState, headers: &HeaderMap, body: Body) -> Result<Accepted, Refusal> {
    let cfg = &state.upgrade;

    // 1. Operator credential only. The token is compared by the same
    //    constant-time helper the WebSocket gate uses and is never logged.
    let presented = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok());
    let Some(raw) = presented else {
        return Err(Refusal::BadHeader);
    };
    let (scheme, token) = raw.split_once(' ').unwrap_or((raw, ""));
    let token = token.trim();
    if !scheme.eq_ignore_ascii_case("bearer") || token.is_empty() {
        return Err(Refusal::BadHeader);
    }
    match state.authenticate(Some(token)) {
        Some(AuthScope::Full) => {}
        Some(AuthScope::ReadOnly) => return Err(Refusal::ReadOnly),
        None => return Err(Refusal::NotOperator),
    }

    // 2. Platform: a transient user unit is Linux-only.
    if !cfg.platform_supported {
        return Err(Refusal::UnsupportedPlatform);
    }

    // 3. Opt-in gate. Nothing below this point happens while it is off.
    if !cfg.enabled {
        return Err(Refusal::Disabled);
    }

    // 4. Headers.
    let to_version = headers
        .get(HEADER_VERSION)
        .and_then(|v| v.to_str().ok())
        .and_then(normalize_version)
        .ok_or(Refusal::BadHeader)?;
    let sha256 = headers
        .get(HEADER_SHA256)
        .and_then(|v| v.to_str().ok())
        .and_then(normalize_sha256)
        .ok_or(Refusal::BadHeader)?;

    // 5. One upgrade at a time, in this process and on this host.
    let _guard = state.upgrade_lock.lock().await;
    {
        let probe = cfg.clone();
        let active = tokio::task::spawn_blocking(move || unit_active(&probe))
            .await
            .unwrap_or(false);
        if active {
            return Err(Refusal::Busy);
        }
    }

    // 6. No downgrade, and no same-version push: refused before a byte of the
    //    body is written.
    if !is_newer(&to_version, &state.agent_version) {
        return Err(Refusal::NotNewer);
    }

    // 7. Stream the body to a 0600 file, hashing while writing.
    let dir = cfg.updates_dir();
    create_private_dir(&dir).map_err(|_| Refusal::Staging)?;
    // A client that disconnects mid-upload leaves a partial archive and no
    // handler to remove it. Sweep every archive here, before writing: none of
    // them can be an input to a running unit (the installer runs from a
    // staging directory), and the push in flight re-creates the current one.
    sweep_archives(&dir);
    let archive = dir.join(format!("{to_version}-{sha256}.tar.gz"));
    receive(body, &archive, &sha256).await?;

    // 8. Verify the archive and stage it. Blocking work: gzip, tar, sha256
    //    and writes must not stall the metrics runtime.
    let staging = dir.join(format!("staging-{to_version}-{sha256}"));
    let running = state.agent_version.clone();
    let verified = {
        let (archive, staging, to_version) = (archive.clone(), staging.clone(), to_version.clone());
        tokio::task::spawn_blocking(move || verify_and_extract(&archive, &staging, &to_version))
            .await
    };
    let verified = match verified {
        Ok(Ok(())) => Ok(()),
        Ok(Err(r)) => Err(r),
        Err(_) => Err(Refusal::Staging),
    };
    if let Err(r) = verified {
        let _ = std::fs::remove_file(&archive);
        return Err(r);
    }

    // 9. The archive has done its job: the installer runs from the staged
    //    directory. Prune older entries, then start exactly one unit.
    let _ = std::fs::remove_file(&archive);
    {
        let (dir, staging) = (dir.clone(), staging.clone());
        let _ =
            tokio::task::spawn_blocking(move || prune(&dir, &staging, MAX_UPDATE_ENTRIES)).await;
    }
    let installer = staging.join("install-agent.sh");
    let started = {
        let cfg = cfg.clone();
        tokio::task::spawn_blocking(move || start_unit(&cfg, &installer)).await
    };
    match started {
        Ok(Ok(())) => {}
        Ok(Err(r)) => return Err(r),
        Err(_) => return Err(Refusal::UnitStart(String::new())),
    }

    Ok(Accepted {
        from_version: running,
        to_version,
        sha256,
        unit: UNIT.to_string(),
    })
}

/// Stream `body` into `dest` (mode 600), hashing as it goes. The file is
/// removed on every refusal so a refused push leaves nothing behind.
pub async fn receive(body: Body, dest: &Path, expect_sha256: &str) -> Result<(), Refusal> {
    use tokio::io::AsyncWriteExt;

    let mut opts = tokio::fs::OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        opts.mode(0o600);
    }
    let mut file = match opts.open(dest).await {
        Ok(f) => f,
        Err(_) => return Err(Refusal::Staging),
    };

    let mut hasher = Sha256::new();
    let mut written: u64 = 0;
    let mut stream = body.into_data_stream();
    while let Some(chunk) = stream.next().await {
        // The route raises axum's default body limit; a body that is still
        // too large (or a broken upload) ends here with 413.
        let Ok(chunk) = chunk else {
            let _ = tokio::fs::remove_file(dest).await;
            return Err(Refusal::TooLarge);
        };
        written += chunk.len() as u64;
        if written > MAX_ARCHIVE_BYTES as u64 {
            drop(file);
            let _ = tokio::fs::remove_file(dest).await;
            return Err(Refusal::TooLarge);
        }
        hasher.update(&chunk);
        if file.write_all(&chunk).await.is_err() {
            drop(file);
            let _ = tokio::fs::remove_file(dest).await;
            return Err(Refusal::Staging);
        }
    }
    if file.sync_all().await.is_err() || file.flush().await.is_err() {
        drop(file);
        let _ = tokio::fs::remove_file(dest).await;
        return Err(Refusal::Staging);
    }
    drop(file);

    if secret::hex(hasher.finalize().as_slice()) != expect_sha256 {
        let _ = tokio::fs::remove_file(dest).await;
        return Err(Refusal::Archive("sha256 mismatch"));
    }
    Ok(())
}

// ------------------------------------------------------------- archive work

struct Member {
    name: String,
    data: Vec<u8>,
}

/// Verify the pushed archive and extract it into `staging`.
///
/// Order matters: a path member is reported as such, then the member set,
/// then the archive's own `SHA256SUMS`, then `BUILD`. Nothing is extracted
/// until all four checks pass.
pub fn verify_and_extract(archive: &Path, staging: &Path, version: &str) -> Result<(), Refusal> {
    let members = read_members(archive)?;
    verify_members(&members, version)?;
    extract(&members, staging)
}

fn read_members(archive: &Path) -> Result<Vec<Member>, Refusal> {
    let file = std::fs::File::open(archive).map_err(|_| Refusal::Archive("unreadable archive"))?;
    let mut r = flate2::read::GzDecoder::new(file);
    let mut members: Vec<Member> = Vec::new();
    let mut total: u64 = 0;

    loop {
        let mut block = [0u8; 512];
        match r.read_exact(&mut block) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => break,
            Err(_) => return Err(Refusal::Archive("unreadable archive")),
        }
        if block.iter().all(|b| *b == 0) {
            break;
        }
        if !header_checksum_ok(&block) {
            return Err(Refusal::Archive("unreadable archive"));
        }
        let name = field_str(&block[0..100]);
        let prefix = field_str(&block[345..500]);
        if !prefix.is_empty() || name.is_empty() {
            return Err(Refusal::Archive("path member"));
        }
        let name = std::str::from_utf8(name)
            .map_err(|_| Refusal::Archive("member set"))?
            .to_string();
        if name.contains('/') || name.contains('\\') || name == "." || name == ".." {
            return Err(Refusal::Archive("path member"));
        }
        // Regular files only: no directories, links, or GNU long names.
        if !matches!(block[156], b'0' | 0) {
            return Err(Refusal::Archive("member set"));
        }
        let size = parse_octal(&block[124..136]).ok_or(Refusal::Archive("unreadable archive"))?;
        total = total.saturating_add(size);
        if total > MAX_UNPACKED_BYTES || size > MAX_UNPACKED_BYTES {
            return Err(Refusal::Archive("expanded size"));
        }
        let mut data = vec![0u8; size as usize];
        r.read_exact(&mut data)
            .map_err(|_| Refusal::Archive("unreadable archive"))?;
        let pad = ((512 - (size % 512)) % 512) as usize;
        if pad > 0 {
            let mut tail = [0u8; 512];
            r.read_exact(&mut tail[..pad])
                .map_err(|_| Refusal::Archive("unreadable archive"))?;
        }
        members.push(Member { name, data });
    }
    Ok(members)
}

fn verify_members(members: &[Member], version: &str) -> Result<(), Refusal> {
    // 1. Member set: exactly the Linux package members, each once.
    if members.len() != PKG_MEMBERS.len() {
        return Err(Refusal::Archive("member set"));
    }
    for want in PKG_MEMBERS {
        if members.iter().filter(|m| m.name == want).count() != 1 {
            return Err(Refusal::Archive("member set"));
        }
    }

    // 2. The archive's own SHA256SUMS must cover exactly the payload members
    //    and verify them. The format is sha256sum's: 64 hex, two spaces, a
    //    bare name — the same shape `deploy/install-agent.sh` enforces.
    let sums = member(members, "SHA256SUMS")?;
    let text = std::str::from_utf8(sums).map_err(|_| Refusal::Archive("inner sums"))?;
    let mut covered: Vec<(&str, &str)> = Vec::new();
    for line in text.lines() {
        if line.is_empty() {
            continue;
        }
        if line.len() < 67 {
            return Err(Refusal::Archive("inner sums"));
        }
        let (digest, rest) = line.split_at(64);
        if normalize_sha256(digest).is_none() {
            return Err(Refusal::Archive("inner sums"));
        }
        let Some(name) = rest.strip_prefix("  ") else {
            return Err(Refusal::Archive("inner sums"));
        };
        if !PKG_SUMMED.contains(&name) || covered.iter().any(|(_, n)| *n == name) {
            return Err(Refusal::Archive("inner sums"));
        }
        covered.push((digest, name));
    }
    if covered.len() != PKG_SUMMED.len() {
        return Err(Refusal::Archive("inner sums"));
    }
    for want in PKG_SUMMED {
        let Some((digest, _)) = covered.iter().find(|(_, n)| *n == want) else {
            return Err(Refusal::Archive("inner sums"));
        };
        if sha256_hex(member(members, want)?) != *digest {
            return Err(Refusal::Archive("inner sums"));
        }
    }

    // 3. BUILD's version must be the version the client named.
    let build = member(members, "BUILD")?;
    let text = std::str::from_utf8(build).map_err(|_| Refusal::Archive("BUILD version"))?;
    let declared = text
        .lines()
        .find_map(|l| l.strip_prefix("version="))
        .map(str::trim)
        .ok_or(Refusal::Archive("BUILD version"))?;
    if declared != version {
        return Err(Refusal::Archive("BUILD version"));
    }
    Ok(())
}

fn member<'a>(members: &'a [Member], name: &str) -> Result<&'a [u8], Refusal> {
    members
        .iter()
        .find(|m| m.name == name)
        .map(|m| m.data.as_slice())
        .ok_or(Refusal::Archive("member set"))
}

/// Write the verified members into `staging` with explicit modes: the two
/// executables 0755 (the unit execs `install-agent.sh`), the rest 0644.
fn extract(members: &[Member], staging: &Path) -> Result<(), Refusal> {
    if staging.exists() {
        std::fs::remove_dir_all(staging).map_err(|_| Refusal::Staging)?;
    }
    create_private_dir(staging).map_err(|_| Refusal::Staging)?;
    for m in members {
        let mode = match m.name.as_str() {
            "ebbtop-agent" | "install-agent.sh" => 0o755,
            _ => 0o644,
        };
        let path = staging.join(&m.name);
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(mode);
        }
        let mut f = opts.open(&path).map_err(|_| Refusal::Staging)?;
        use std::io::Write;
        f.write_all(&m.data).map_err(|_| Refusal::Staging)?;
        f.sync_all().map_err(|_| Refusal::Staging)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode));
        }
    }
    Ok(())
}

fn field_str(field: &[u8]) -> &[u8] {
    let end = field.iter().position(|b| *b == 0).unwrap_or(field.len());
    &field[..end]
}

fn parse_octal(field: &[u8]) -> Option<u64> {
    let trimmed: Vec<u8> = field.iter().copied().skip_while(|b| *b == b' ').collect();
    let trimmed: Vec<u8> = trimmed
        .into_iter()
        .take_while(|b| *b != 0 && *b != b' ')
        .collect();
    if trimmed.is_empty() {
        return Some(0);
    }
    let mut v: u64 = 0;
    for b in trimmed {
        if !(b'0'..=b'7').contains(&b) {
            return None;
        }
        v = v.checked_mul(8)?.checked_add((b - b'0') as u64)?;
    }
    Some(v)
}

/// The tar header checksum: the byte sum of the header with the checksum
/// field read as spaces. A header that fails this is not a tar archive.
fn header_checksum_ok(block: &[u8; 512]) -> bool {
    let Some(stored) = parse_octal(&block[148..156]) else {
        return false;
    };
    let sum: u64 = block
        .iter()
        .enumerate()
        .map(|(i, b)| {
            if (148..156).contains(&i) {
                32u64
            } else {
                *b as u64
            }
        })
        .sum();
    stored == sum
}

fn create_private_dir(dir: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
    }
    Ok(())
}

// ------------------------------------------------------------- unit control

fn apply_tool_path(cmd: &mut Command, cfg: &UpgradeConfig) {
    if let Some(dir) = &cfg.tool_path {
        let mut path = dir.clone().into_os_string();
        if let Some(existing) = std::env::var_os("PATH") {
            path.push(":");
            path.push(existing);
        }
        cmd.env("PATH", path);
    }
}

/// Is a transient upgrade unit already active? The timer is what is active
/// during `--on-active`, so both names are probed; `is-active` succeeds when
/// any of them is active. A probe that cannot run reads as "not active" and
/// leaves the decision to `systemd-run`, which refuses a duplicate unit.
pub fn unit_active(cfg: &UpgradeConfig) -> bool {
    let mut cmd = Command::new("systemctl");
    apply_tool_path(&mut cmd, cfg);
    cmd.args(["--user", "is-active", "--quiet", UNIT_TIMER, UNIT_SERVICE])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    matches!(cmd.status(), Ok(s) if s.success())
}

/// Start exactly one transient unit:
///
/// ```text
/// systemd-run --user --unit=ebbtop-agent-upgrade --on-active=2 --collect \
///   <staging>/install-agent.sh --update --prebuilt
/// ```
///
/// `--collect` keeps a finished run from lingering as a failed unit, and the
/// missing `--wait`/`--pipe` is deliberate: the HTTP reply must flush before
/// the installer stops the agent.
pub fn start_unit(cfg: &UpgradeConfig, installer: &Path) -> Result<(), Refusal> {
    let mut cmd = Command::new("systemd-run");
    apply_tool_path(&mut cmd, cfg);
    cmd.arg("--user")
        .arg(format!("--unit={UNIT}"))
        .arg(format!("--on-active={UNIT_DELAY_SECS}"))
        .arg("--collect")
        .arg(installer)
        .arg("--update")
        .arg("--prebuilt")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    match cmd.output() {
        Ok(out) if out.status.success() => Ok(()),
        Ok(out) => {
            let err = String::from_utf8_lossy(&out.stderr);
            let last = err
                .lines()
                .map(str::trim)
                .rfind(|l| !l.is_empty())
                .unwrap_or("")
                .to_string();
            Err(Refusal::UnitStart(last))
        }
        Err(_) => Err(Refusal::UnitStart("systemd-run could not be run".into())),
    }
}

/// Remove every `*.tar.gz` under `updates/`. Archives are transient: the
/// installer runs from the staged directory, so no archive can be an input to
/// a unit that is still running, and a refused or abandoned upload must not
/// accumulate.
pub fn sweep_archives(dir: &Path) -> Vec<String> {
    let mut removed = Vec::new();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return removed;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_file() && path.extension().is_some_and(|e| e == "gz") {
            let name = path
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_default();
            if std::fs::remove_file(&path).is_ok() {
                removed.push(name);
            }
        }
    }
    removed
}

/// Keep the newest `keep` entries under `updates/`, never removing
/// `protect` (the staging directory the unit is about to run).
pub fn prune(dir: &Path, protect: &Path, keep: usize) -> std::io::Result<Vec<String>> {
    let mut entries: Vec<(std::time::SystemTime, PathBuf)> = Vec::new();
    for entry in std::fs::read_dir(dir)? {
        let Ok(entry) = entry else { continue };
        let path = entry.path();
        let at = entry
            .metadata()
            .and_then(|m| m.modified())
            .unwrap_or(std::time::SystemTime::UNIX_EPOCH);
        entries.push((at, path));
    }
    entries.sort_by_key(|a| std::cmp::Reverse(a.0));
    let mut removed = Vec::new();
    // `keep` counts every entry. `protect` is never removed, so it consumes
    // one slot even if its timestamp places it last.
    let protected = entries.iter().filter(|(_, p)| p == protect).count();
    let mut budget = keep.saturating_sub(protected);
    for (_, path) in entries {
        if path == protect {
            continue;
        }
        if budget > 0 {
            budget -= 1;
            continue;
        }
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default();
        let ok = if path.is_dir() {
            std::fs::remove_dir_all(&path).is_ok()
        } else {
            std::fs::remove_file(&path).is_ok()
        };
        if ok {
            removed.push(name);
        }
    }
    Ok(removed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    // ------------------------------------------------------------ tar and gzip

    fn octal_field(value: u64, len: usize) -> Vec<u8> {
        let s = format!("{value:0width$o}", width = len - 1);
        let mut v = s.into_bytes();
        v.truncate(len - 1);
        v.push(0);
        v
    }

    fn header(name: &str, size: usize, mode: u32, typeflag: u8) -> [u8; 512] {
        let mut b = [0u8; 512];
        b[..name.len()].copy_from_slice(name.as_bytes());
        b[100..108].copy_from_slice(&octal_field(mode as u64, 8));
        b[108..116].copy_from_slice(&octal_field(0, 8));
        b[116..124].copy_from_slice(&octal_field(0, 8));
        b[124..136].copy_from_slice(&octal_field(size as u64, 12));
        b[136..148].copy_from_slice(&octal_field(0, 12));
        b[156] = typeflag;
        b[257..263].copy_from_slice(b"ustar\0");
        b[263..265].copy_from_slice(b"00");
        for slot in &mut b[148..156] {
            *slot = b' ';
        }
        let sum: u64 = b.iter().map(|x| *x as u64).sum();
        let text = format!("{sum:06o}\0 ");
        b[148..156].copy_from_slice(text.as_bytes());
        b
    }

    fn make_tar(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut out = Vec::new();
        for (name, data) in entries {
            out.extend_from_slice(&header(name, data.len(), 0o644, b'0'));
            out.extend_from_slice(data);
            let pad = (512 - (data.len() % 512)) % 512;
            out.extend(std::iter::repeat_n(0u8, pad));
        }
        out.extend(std::iter::repeat_n(0u8, 1024));
        out
    }

    fn gzip(bytes: &[u8]) -> Vec<u8> {
        let mut enc = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        enc.write_all(bytes).unwrap();
        enc.finish().unwrap()
    }

    /// A package the bootstrap wrapper would accept, with `version` in BUILD
    /// and an optional override for one member's content.
    struct Pkg {
        members: Vec<(String, Vec<u8>)>,
    }

    impl Pkg {
        fn new(version: &str) -> Self {
            let payload: Vec<(String, Vec<u8>)> = vec![
                ("BUILD".into(), format!("commit=7410726\nversion={version}\n").into_bytes()),
                ("ebbtop-agent".into(), b"\x7fELF fake agent binary".to_vec()),
                ("ebbtop-agent.service".into(), b"[Service]\nExecStart=%h/services/ebbtop-agent/bin/ebbtop-agent --port 45976\n".to_vec()),
                ("THIRD-PARTY-NOTICES".into(), b"third party notices\n".to_vec()),
                ("install-agent.sh".into(), b"#!/bin/sh\nexit 0\n".to_vec()),
            ];
            let mut sums = String::new();
            for (name, data) in &payload {
                if PKG_SUMMED.contains(&name.as_str()) {
                    sums.push_str(&format!("{}  {}\n", sha256_hex(data), name));
                }
            }
            let mut members = payload;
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

        /// Recompute `SHA256SUMS` from the current payload, so a case can
        /// change one member and still be internally consistent.
        fn rebuild_sums(mut self) -> Self {
            let mut sums = String::new();
            for (name, data) in &self.members {
                if PKG_SUMMED.contains(&name.as_str()) {
                    sums.push_str(&format!("{}  {}\n", sha256_hex(data), name));
                }
            }
            if let Some(slot) = self.members.iter_mut().find(|(n, _)| n == "SHA256SUMS") {
                slot.1 = sums.into_bytes();
            } else {
                self.members.push(("SHA256SUMS".into(), sums.into_bytes()));
            }
            self
        }

        fn bytes(&self) -> Vec<u8> {
            let entries: Vec<(&str, &[u8])> = self
                .members
                .iter()
                .map(|(n, d)| (n.as_str(), d.as_slice()))
                .collect();
            gzip(&make_tar(&entries))
        }

        fn written(&self, dir: &Path) -> PathBuf {
            let path = dir.join("pkg.tar.gz");
            std::fs::write(&path, self.bytes()).unwrap();
            path
        }
    }

    fn tmp() -> tempfile::TempDir {
        tempfile::tempdir().unwrap()
    }

    // ---------------------------------------------------------------- parsing

    #[test]
    fn version_header_is_dotted_numeric_and_may_carry_the_tag_prefix() {
        assert_eq!(normalize_version("0.5.1").as_deref(), Some("0.5.1"));
        assert_eq!(normalize_version("v0.5.1").as_deref(), Some("0.5.1"));
        assert_eq!(normalize_version(" 0.5.1 ").as_deref(), Some("0.5.1"));
        for bad in [
            "",
            "v",
            "0..1",
            ".0.1",
            "0.5.1-rc1",
            "0.5.1/../..",
            "../0.5.1",
            "0.5.1+meta",
            "1.1234567890",
        ] {
            assert_eq!(normalize_version(bad), None, "{bad} must be refused");
        }
    }

    #[test]
    fn sha256_header_must_be_64_lowercase_hex() {
        let ok = "a".repeat(64);
        assert_eq!(normalize_sha256(&ok).as_deref(), Some(ok.as_str()));
        assert_eq!(normalize_sha256(&ok.to_uppercase()), None);
        assert_eq!(normalize_sha256(&ok[..63]), None);
        assert_eq!(normalize_sha256(&format!("{ok}0")), None);
        assert_eq!(normalize_sha256(&"g".repeat(64)), None);
        assert_eq!(normalize_sha256(""), None);
    }

    #[test]
    fn only_a_strictly_newer_target_passes() {
        assert!(is_newer("0.5.1", "0.5.0"));
        assert!(is_newer("0.6.0", "0.5.9"));
        assert!(!is_newer("0.5.0", "0.5.0"));
        assert!(!is_newer("0.4.9", "0.5.0"));
        assert!(is_newer("0.5.1.1", "0.5.1"));
        assert!(is_newer("1", "0.9.9"));
        assert!(!is_newer("nope", "0.5.0"));
        assert!(!is_newer("0.5.1", "nope"));
    }

    #[test]
    fn the_wire_names_are_pinned() {
        // A one-character slip here is invisible to the client and refuses
        // every real push, so the contract names are asserted literally.
        assert_eq!(UPGRADE_PATH, "/agent-upgrade");
        assert_eq!(HEADER_VERSION, "x-ebbtop-target-version");
        assert_eq!(HEADER_SHA256, "x-ebbtop-sha256");
        assert_eq!(UNIT, "ebbtop-agent-upgrade");
        assert_eq!(UPDATES_DIR, "updates");
    }

    #[test]
    fn the_gate_is_exactly_one() {
        assert!(gate_enabled(Some("1")));
        assert!(gate_enabled(Some(" 1 ")));
        for off in [
            None,
            Some(""),
            Some("0"),
            Some("true"),
            Some("yes"),
            Some("2"),
        ] {
            assert!(!gate_enabled(off), "{off:?} must keep the endpoint off");
        }
        // The shipped resolution: unset in this environment means off.
        if std::env::var_os("EBBTOP_ALLOW_REMOTE_UPGRADE").is_none() {
            let cfg = UpgradeConfig::from_env("/tmp/ebbtop-test-state");
            assert!(!cfg.enabled, "unset must resolve to off");
        }
    }

    #[test]
    fn refusal_statuses_match_the_spec_table() {
        assert_eq!(Refusal::BadHeader.status(), 400);
        assert_eq!(Refusal::Disabled.status(), 403);
        assert_eq!(Refusal::ReadOnly.status(), 403);
        assert_eq!(Refusal::NotNewer.status(), 409);
        assert_eq!(Refusal::Busy.status(), 409);
        assert_eq!(Refusal::TooLarge.status(), 413);
        assert_eq!(Refusal::Archive("member set").status(), 422);
        assert_eq!(Refusal::Staging.status(), 500);
        assert_eq!(Refusal::UnitStart(String::new()).status(), 500);
        assert_eq!(Refusal::UnsupportedPlatform.status(), 501);
        // Wire reasons are stable and carry no token material.
        assert_eq!(Refusal::Disabled.reason(), "remote upgrade disabled");
        assert_eq!(Refusal::ReadOnly.reason(), "read-only token scope");
        assert_eq!(Refusal::NotNewer.reason(), "target version is not newer");
        assert_eq!(Refusal::TooLarge.reason(), "package too large");
        assert_eq!(
            Refusal::Archive("member set").reason(),
            "archive refused: member set"
        );
        assert_eq!(Refusal::Staging.reason(), "staging failed");
        assert_eq!(
            Refusal::UnitStart(String::new()).reason(),
            "upgrade unit did not start"
        );
        assert_eq!(
            Refusal::UnsupportedPlatform.reason(),
            "unsupported platform"
        );
    }

    // --------------------------------------------------------------- archives

    #[test]
    fn a_valid_package_is_verified_and_staged() {
        let dir = tmp();
        let pkg = Pkg::new("0.5.9");
        let archive = pkg.written(dir.path());
        let staging = dir.path().join("staging");
        verify_and_extract(&archive, &staging, "0.5.9").unwrap();

        let names: Vec<String> = std::fs::read_dir(&staging)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().to_string())
            .collect();
        assert_eq!(names.len(), PKG_MEMBERS.len());
        for want in PKG_MEMBERS {
            assert!(names.iter().any(|n| n == want), "{want} was not staged");
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(staging.join("install-agent.sh"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o755, "the unit execs install-agent.sh");
        }
    }

    #[test]
    fn a_wrong_member_set_is_refused() {
        let dir = tmp();
        let archive = Pkg::new("0.5.9")
            .with("extra-note.txt", b"hello".to_vec())
            .written(dir.path());
        assert_eq!(
            verify_and_extract(&archive, &dir.path().join("s"), "0.5.9"),
            Err(Refusal::Archive("member set"))
        );

        // A package missing a member is refused the same way.
        let mut pkg = Pkg::new("0.5.9");
        pkg.members.retain(|(n, _)| n != "THIRD-PARTY-NOTICES");
        let archive = pkg.written(dir.path());
        assert_eq!(
            verify_and_extract(&archive, &dir.path().join("s2"), "0.5.9"),
            Err(Refusal::Archive("member set"))
        );
    }

    #[test]
    fn a_path_member_is_refused() {
        let dir = tmp();
        // A member that is a path even though the name would otherwise be
        // plausible: the tar name field carries a directory component.
        let archive = Pkg::new("0.5.9")
            .with("sub/ebbtop-agent", b"x".to_vec())
            .written(dir.path());
        assert_eq!(
            verify_and_extract(&archive, &dir.path().join("s"), "0.5.9"),
            Err(Refusal::Archive("path member"))
        );
    }

    #[test]
    fn inner_sums_must_verify_the_members() {
        let dir = tmp();
        // Same member set, but SHA256SUMS lies about one member.
        let archive = Pkg::new("0.5.9")
            .with(
                "SHA256SUMS",
                format!(
                    "{}  BUILD\n{}  ebbtop-agent\n{}  ebbtop-agent.service\n{}  THIRD-PARTY-NOTICES\n",
                    "0".repeat(64),
                    sha256_hex(b"\x7fELF fake agent binary"),
                    sha256_hex(b"[Service]\nExecStart=%h/services/ebbtop-agent/bin/ebbtop-agent --port 45976\n"),
                    sha256_hex(b"third party notices\n"),
                )
                .into_bytes(),
            )
            .written(dir.path());
        assert_eq!(
            verify_and_extract(&archive, &dir.path().join("s"), "0.5.9"),
            Err(Refusal::Archive("inner sums"))
        );

        // A SHA256SUMS that does not cover all four payload members.
        let archive = Pkg::new("0.5.9")
            .with(
                "SHA256SUMS",
                format!(
                    "{}  BUILD\n{}  ebbtop-agent\n",
                    sha256_hex(b"commit=7410726\nversion=0.5.9\n"),
                    sha256_hex(b"\x7fELF fake agent binary")
                )
                .into_bytes(),
            )
            .written(dir.path());
        assert_eq!(
            verify_and_extract(&archive, &dir.path().join("s2"), "0.5.9"),
            Err(Refusal::Archive("inner sums"))
        );
    }

    #[test]
    fn build_version_must_equal_the_header() {
        let dir = tmp();
        // An internally consistent 0.5.8 package pushed as 0.5.9.
        let archive = Pkg::new("0.5.8").written(dir.path());
        assert_eq!(
            verify_and_extract(&archive, &dir.path().join("s"), "0.5.9"),
            Err(Refusal::Archive("BUILD version"))
        );
        // A BUILD with no version line at all (sums rebuilt so the refusal is
        // BUILD's, not the inner sums').
        let archive = Pkg::new("0.5.9")
            .with("BUILD", b"commit=7410726\n".to_vec())
            .rebuild_sums()
            .written(dir.path());
        assert_eq!(
            verify_and_extract(&archive, &dir.path().join("s2"), "0.5.9"),
            Err(Refusal::Archive("BUILD version"))
        );
    }

    #[test]
    fn a_non_gzip_body_is_an_unreadable_archive() {
        let dir = tmp();
        let path = dir.path().join("not-a-tarball.tar.gz");
        std::fs::write(&path, b"definitely not gzip").unwrap();
        assert_eq!(
            verify_and_extract(&path, &dir.path().join("s"), "0.5.9"),
            Err(Refusal::Archive("unreadable archive"))
        );
    }

    #[test]
    fn a_corrupt_tar_header_is_an_unreadable_archive() {
        let dir = tmp();
        let mut tar = make_tar(&[("BUILD", b"version=0.5.9\n")]);
        tar[0] ^= 0xff; // break the first header's checksum
        let path = dir.path().join("broken.tar.gz");
        std::fs::write(&path, gzip(&tar)).unwrap();
        assert_eq!(
            verify_and_extract(&path, &dir.path().join("s"), "0.5.9"),
            Err(Refusal::Archive("unreadable archive"))
        );
    }

    #[tokio::test]
    async fn receive_writes_a_private_file_and_verifies_the_hash() {
        let dir = tmp();
        let dest = dir.path().join("pkg.tar.gz");
        let body = vec![7u8; 4096];
        let want = sha256_hex(&body);
        receive(Body::from(body.clone()), &dest, &want)
            .await
            .unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), body);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&dest).unwrap().permissions().mode() & 0o777;
            assert_eq!(
                mode, 0o600,
                "a pushed archive must not be readable by others"
            );
        }
    }

    #[tokio::test]
    async fn a_hash_mismatch_deletes_the_staged_archive() {
        let dir = tmp();
        let dest = dir.path().join("pkg.tar.gz");
        let err = receive(Body::from(vec![1u8; 128]), &dest, &"0".repeat(64))
            .await
            .unwrap_err();
        assert_eq!(err, Refusal::Archive("sha256 mismatch"));
        assert_eq!(err.status(), 422);
        assert!(!dest.exists(), "a refused upload leaves no file");
    }

    #[tokio::test]
    async fn an_oversized_body_is_refused_and_deleted() {
        let dir = tmp();
        let dest = dir.path().join("pkg.tar.gz");
        let body = vec![0u8; MAX_ARCHIVE_BYTES + 1];
        let err = receive(Body::from(body), &dest, &"0".repeat(64))
            .await
            .unwrap_err();
        assert_eq!(err, Refusal::TooLarge);
        assert!(!dest.exists(), "an oversized upload leaves no file");
    }

    #[test]
    fn sweep_archives_removes_only_archives() {
        let dir = tmp();
        let updates = dir.path().join("updates");
        std::fs::create_dir_all(updates.join("staging-0.5.9-abc")).unwrap();
        std::fs::write(updates.join("0.5.9-abc.tar.gz"), b"partial").unwrap();
        std::fs::write(updates.join("stale.tar.gz"), b"partial").unwrap();
        let mut removed = sweep_archives(&updates);
        removed.sort();
        assert_eq!(removed, vec!["0.5.9-abc.tar.gz", "stale.tar.gz"]);
        assert!(
            updates.join("staging-0.5.9-abc").is_dir(),
            "staging survives"
        );
        assert!(!updates.join("0.5.9-abc.tar.gz").exists());
        assert!(!updates.join("stale.tar.gz").exists());
    }

    #[test]
    fn prune_keeps_the_newest_entries_and_protects_the_new_staging_dir() {
        let dir = tmp();
        let updates = dir.path().join("updates");
        std::fs::create_dir_all(&updates).unwrap();
        for name in ["staging-old", "staging-mid", "staging-new"] {
            let p = updates.join(name);
            std::fs::create_dir_all(&p).unwrap();
            std::fs::write(p.join("BUILD"), b"x").unwrap();
            // Distinct mtimes so "newest" is well defined on a coarse clock.
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let protect = updates.join("staging-new");
        let removed = prune(&updates, &protect, MAX_UPDATE_ENTRIES).unwrap();
        assert_eq!(removed, vec!["staging-old".to_string()]);
        let left: Vec<String> = std::fs::read_dir(&updates)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().to_string())
            .collect();
        assert_eq!(left.len(), 2, "{left:?}");
        assert!(left.iter().any(|n| n == "staging-new"));
    }

    #[test]
    fn start_unit_uses_the_one_proven_argv() {
        let dir = tmp();
        let tools = dir.path().join("tools");
        std::fs::create_dir_all(&tools).unwrap();
        let log = dir.path().join("argv.log");
        let script = format!(
            "#!/bin/sh\n{{ for a in \"$@\"; do printf '%s\\n' \"$a\"; done; printf '===\\n'; }} >> {}\nexit 0\n",
            log.display()
        );
        let path = tools.join("systemd-run");
        std::fs::write(&path, script).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let cfg = UpgradeConfig {
            enabled: true,
            platform_supported: true,
            state_dir: dir.path().to_path_buf(),
            tool_path: Some(tools),
            events: Arc::new(Mutex::new(Vec::new())),
        };
        let installer = dir.path().join("staging").join("install-agent.sh");
        start_unit(&cfg, &installer).unwrap();
        let logged = std::fs::read_to_string(&log).unwrap();
        let expected = format!(
            "--user\n--unit={UNIT}\n--on-active={UNIT_DELAY_SECS}\n--collect\n{}\n--update\n--prebuilt\n===\n",
            installer.display()
        );
        assert_eq!(logged, expected);
    }

    #[test]
    fn a_failing_systemd_run_is_a_unit_start_refusal() {
        let dir = tmp();
        let tools = dir.path().join("tools");
        std::fs::create_dir_all(&tools).unwrap();
        let path = tools.join("systemd-run");
        std::fs::write(&path, "#!/bin/sh\necho 'unit already exists' >&2\nexit 1\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let cfg = UpgradeConfig {
            enabled: true,
            platform_supported: true,
            state_dir: dir.path().to_path_buf(),
            tool_path: Some(tools),
            events: Arc::new(Mutex::new(Vec::new())),
        };
        let err = start_unit(&cfg, &dir.path().join("install-agent.sh")).unwrap_err();
        assert_eq!(err.status(), 500);
        assert_eq!(err.reason(), "upgrade unit did not start");
        assert!(
            journal_line(&err).contains("unit already exists"),
            "{err:?}"
        );
    }
}
