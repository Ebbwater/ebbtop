//! ebbtop 0.5.1: the pushed agent upgrade (`POST /agent-upgrade`).
//!
//! The client downloads the release tarball, checks it against the release
//! `SHA256SUMS`, and POSTs it here. This module is the host side of that
//! push, and it is deliberately narrow:
//!
//! * the **operator** token is the only credential, and it must also be
//!   absent from `clients.json`. A `/pair` credential, and a credential
//!   deliberately configured in both stores, is refused: an enrolled
//!   read-only identity must never inherit operator scope here;
//! * the endpoint is off unless `EBBTOP_ALLOW_REMOTE_UPGRADE=1` is in the
//!   agent's environment (`agent.env` on Linux, `--env-file` on macOS);
//! * the body is read into **one owned buffer** under the 16 MiB cap. That
//!   buffer is hashed, compared with the header, parsed and written out; no
//!   file is closed and reopened by pathname, so the bytes that were verified
//!   are the bytes that are staged;
//! * the archive is refused unless the member set is exactly the Linux
//!   package with the members the bootstrap wrapper accepts, no member is a
//!   path, no member is a link or a directory or a base-256 size, the tar
//!   framing (end-of-archive record plus at most 64 KiB of zero padding) is
//!   complete, the gzip stream ends cleanly, its own `SHA256SUMS` verifies the
//!   four payload members, and its `BUILD` `version=` equals the header;
//! * custody is fail-closed over the whole chain: `updates/`, the staging
//!   directory and every ancestor up to and including the state directory must
//!   be owned by the agent's uid and must not be group- or other-writable, and
//!   a failed permission change is a refusal, not a note;
//! * admission survives cancellation: the request lock travels into the
//!   blocking stage, the prune and the deferred unit start, so it is released
//!   only once the staged tree is owned by the started unit or removed;
//! * the swap is **not** reimplemented here. One transient user unit runs
//!   the packaged `install-agent.sh --update --prebuilt`, which already
//!   stages, version-checks, probes the binary on loopback, probes the unit,
//!   swaps, restarts and restores on failure.
//!
//! The unit start is tied to the response, not to elapsed time: the response
//! body emits the JSON, and the `systemd-run` invocation runs once those bytes
//! have been handed to the transport. A delayed response therefore cannot
//! outlast a fixed sleep and stop the agent before the client has its `202`.
//!
//! Everything here is journalled exactly once per request: the accept line
//! carries the sha256 and both versions, and every refusal line carries its
//! status, its fixed reason and an **allowlisted diagnostic code**. Raw child
//! output is never journalled, so no path and no token can reach the log.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};

use axum::body::{Body, Bytes};
use axum::http::{HeaderMap, header};
use futures_util::{Stream, StreamExt};
use sha2::{Digest, Sha256};

use crate::secret;
use crate::state::{AppState, OperatorAuth};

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
/// Cap on the expanded archive, so a gzip bomb cannot fill memory or the
/// state directory before the member set is checked.
pub const MAX_UNPACKED_BYTES: u64 = 64 * 1024 * 1024;
/// Zero padding allowed after the two end-of-archive records. A real release
/// pads the archive to a 10240-byte record (a few KiB); everything past this
/// cap is reframing work nobody asked for, so the padding is bounded rather
/// than merely "zero".
pub const MAX_FRAMING_PADDING: u64 = 64 * 1024;
/// Left in `updates/` when a staged tree could not be removed. The next
/// admission clears it, or refuses while the tree it names still exists.
pub const CLEANUP_FAILED_MARKER: &str = ".cleanup-failed";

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
/// `--collect` gives the name back once the run is over, so a later upgrade is
/// not blocked by a leftover unit.
pub const UNIT: &str = "ebbtop-agent-upgrade";
pub const UNIT_SERVICE: &str = "ebbtop-agent-upgrade.service";

/// Oldest systemd whose user manager accepts the argv below (`--collect`
/// arrived in v236). An older manager cannot take the job at all, so it is an
/// unsupported capability (`501`), not an operational failure.
pub const MIN_SYSTEMD_VERSION: u32 = 236;

/// Subdirectory of the agent state directory that holds the staged package
/// the unit runs.
pub const UPDATES_DIR: &str = "updates";
/// Entries kept under `updates/`; older staged packages are pruned. Nothing
/// else lives there: the archive exists only in memory, so `updates/` normally
/// holds the current staging directory and at most one previous one.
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

/// One named manager diagnostic. The variant is the **allowlist**: child
/// output selects one of these and nothing else, so a raw stderr line (which
/// can carry a path or a token) can never reach a reply or the journal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ManagerDiagnostic {
    /// `systemd-run`/`systemctl` is not installed, or no user manager answers.
    NotAvailable,
    /// The manager does not understand the transient-unit options used here.
    OptionUnsupported,
    /// The manager says transient units are not supported on this host.
    TransientUnsupported,
    /// The user manager is older than [`MIN_SYSTEMD_VERSION`].
    SystemdTooOld,
    /// Policy refused the job (polkit, permissions, a masked unit).
    PolicyRefused,
    /// The manager was reachable and accepted the request, but the unit did
    /// not start, and nothing in the allowlist above explains it.
    StartFailed,
}

/// How a refusal is disposed of by the client. `Unsupported` answers `501`
/// (the client falls back to the notice command); `Operational` answers `500`
/// (retryable).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ManagerClass {
    Unsupported,
    Operational,
}

impl ManagerDiagnostic {
    /// The stable, allowlisted code that may appear in a reply or a journal.
    pub fn code(self) -> &'static str {
        match self {
            ManagerDiagnostic::NotAvailable => "manager-not-available",
            ManagerDiagnostic::OptionUnsupported => "manager-option-unsupported",
            ManagerDiagnostic::TransientUnsupported => "manager-transient-units-unsupported",
            ManagerDiagnostic::SystemdTooOld => "manager-too-old",
            ManagerDiagnostic::PolicyRefused => "manager-policy-refused",
            ManagerDiagnostic::StartFailed => "manager-start-failed",
        }
    }

    pub fn class(self) -> ManagerClass {
        match self {
            ManagerDiagnostic::NotAvailable
            | ManagerDiagnostic::OptionUnsupported
            | ManagerDiagnostic::TransientUnsupported
            | ManagerDiagnostic::SystemdTooOld
            | ManagerDiagnostic::PolicyRefused => ManagerClass::Unsupported,
            ManagerDiagnostic::StartFailed => ManagerClass::Operational,
        }
    }

    fn refusal(self) -> Refusal {
        match self.class() {
            ManagerClass::Unsupported => Refusal::UnsupportedManager(self),
            ManagerClass::Operational => Refusal::UnitStart(self),
        }
    }
}

/// One refused push. `status()` and `reason()` are the wire values; the
/// spec's table names 400, 403, 409, 413, 422, 500 and 501.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    /// No `Authorization` header, a non-Bearer scheme, an empty token, or a
    /// header value outside the stable version domain.
    BadHeader,
    /// The request body could not be read in full and was still under the
    /// cap: a broken upload, never an oversized one.
    BadBody,
    /// `EBBTOP_ALLOW_REMOTE_UPGRADE` is unset or not `1`.
    Disabled,
    /// The presented token is a `/pair` credential, or it is present in both
    /// stores, which would otherwise inherit operator scope.
    ReadOnly,
    /// The presented token matched nothing.
    NotOperator,
    /// The target is not newer than the running agent. Nothing is written.
    NotNewer,
    /// A transient upgrade unit is already active.
    Busy,
    /// The supervisor state could not be established, so no second request
    /// is admitted.
    StateUnknown,
    /// Body over [`MAX_ARCHIVE_BYTES`].
    TooLarge,
    /// The archive itself was refused: member set, path member, inner sums,
    /// expanded size, BUILD version, framing, or a sha256 mismatch.
    Archive(&'static str),
    /// The state directory could not be staged privately.
    Staging,
    /// The user manager cannot take a transient unit at all: `501`.
    UnsupportedManager(ManagerDiagnostic),
    /// The manager accepted the job and the unit did not start: `500`.
    UnitStart(ManagerDiagnostic),
    /// No transient unit exists on this platform (macOS).
    UnsupportedPlatform,
}

impl Refusal {
    pub fn status(&self) -> u16 {
        match self {
            Refusal::BadHeader | Refusal::BadBody => 400,
            Refusal::Disabled | Refusal::ReadOnly | Refusal::NotOperator => 403,
            Refusal::NotNewer | Refusal::Busy | Refusal::StateUnknown => 409,
            Refusal::TooLarge => 413,
            Refusal::Archive(_) => 422,
            Refusal::Staging | Refusal::UnitStart(_) => 500,
            Refusal::UnsupportedManager(_) | Refusal::UnsupportedPlatform => 501,
        }
    }

    /// Stable, token-free explanation for the client.
    pub fn reason(&self) -> String {
        match self {
            Refusal::BadHeader => "missing or malformed header".into(),
            Refusal::BadBody => "incomplete request body".into(),
            Refusal::Disabled => "remote upgrade disabled".into(),
            Refusal::ReadOnly => "read-only token scope".into(),
            Refusal::NotOperator => "operator token required".into(),
            Refusal::NotNewer => "target version is not newer".into(),
            Refusal::Busy => "upgrade already in progress".into(),
            Refusal::StateUnknown => "upgrade state unknown".into(),
            Refusal::TooLarge => "package too large".into(),
            Refusal::Archive(why) => format!("archive refused: {why}"),
            Refusal::Staging => "staging failed".into(),
            Refusal::UnsupportedManager(_) => "unsupported manager".into(),
            Refusal::UnitStart(_) => "upgrade unit did not start".into(),
            Refusal::UnsupportedPlatform => "unsupported platform".into(),
        }
    }

    /// The allowlisted code that may appear in the journal.
    pub fn code(&self) -> &'static str {
        match self {
            Refusal::BadHeader => "bad-header",
            Refusal::BadBody => "body-incomplete",
            Refusal::Disabled => "disabled",
            Refusal::ReadOnly => "read-only-scope",
            Refusal::NotOperator => "not-operator",
            Refusal::NotNewer => "not-newer",
            Refusal::Busy => "busy",
            Refusal::StateUnknown => "state-unknown",
            Refusal::TooLarge => "too-large",
            Refusal::Archive(why) => why,
            Refusal::Staging => "staging",
            Refusal::UnsupportedManager(d) | Refusal::UnitStart(d) => d.code(),
            Refusal::UnsupportedPlatform => "platform",
        }
    }
}

/// The supervisor state, as far as the user manager will say. `Unknown` is a
/// refusal condition, never "inactive": a probe that cannot run must not admit
/// a second upgrade.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnitState {
    Inactive,
    Active,
    Unknown,
    /// An operator masked the unit: policy, not a state we can schedule
    /// through.
    Masked,
}

/// What the endpoint needs to know, resolved once at startup (and replaced
/// wholesale in tests). The token is not part of it: the endpoint uses
/// [`AppState::authenticate_operator`].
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
    /// token, a path or raw child output: only fixed strings and an
    /// allowlisted code.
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

/// `X-Ebbtop-Target-Version` → the version used in the staging name and
/// compared with `BUILD`.
///
/// The admitted domain is the stable domain both ends enforce: an optional
/// leading `v`, then **two to four** dot-separated components of one to nine
/// ASCII digits, no pre-release and no build metadata, whole value at most 32
/// bytes. Missing components count as zero when comparing, which is exactly
/// the client's `version::stable_components` rule. Pre-releases cannot reach
/// this endpoint at all (the client refuses them before dispatch, and here
/// they are `400`).
pub fn normalize_version(raw: &str) -> Option<String> {
    let s = raw.trim();
    let s = s.strip_prefix('v').unwrap_or(s);
    if s.is_empty() || s.len() > 32 {
        return None;
    }
    let mut parts = 0usize;
    for part in s.split('.') {
        if part.is_empty() || part.len() > 9 || !part.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        parts += 1;
    }
    if !(2..=4).contains(&parts) {
        return None;
    }
    Some(s.to_string())
}

/// `X-Ebbtop-Sha256` → lowercase hex, exactly 64 characters. Uppercase is
/// refused rather than folded: `sha256sum` emits lowercase, and two spellings
/// of one digest would be two staging names for one archive.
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
        if part.is_empty() || part.len() > 18 || !part.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        out.push(part.parse::<u64>().ok()?);
    }
    if out.is_empty() { None } else { Some(out) }
}

/// Is `target` strictly newer than `running`? Missing components count as
/// zero, so `0.3` equals `0.3.0`. An unparseable side is never "newer", so a
/// malformed header can never cause a downgrade.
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

/// One accepted push, plus the unit start that follows the reply.
pub struct AcceptedReply {
    accepted: Accepted,
    start: Option<StartPlan>,
}

impl AcceptedReply {
    pub fn accepted(&self) -> &Accepted {
        &self.accepted
    }

    /// The response body: one JSON chunk, then the unit start once those bytes
    /// have been handed to the transport, then the end of the body.
    ///
    /// If the start then fails, the body ends with an error instead of a clean
    /// end, so a client on a chunked connection sees a transport failure (the
    /// `500` disposition) rather than a silent `202`; the journal carries the
    /// allowlisted code either way.
    pub fn into_body(self) -> Body {
        let json = serde_json::to_vec(&self.accepted).unwrap_or_else(|_| b"{}".to_vec());
        Body::from_stream(HandoffStream {
            chunk: Some(Bytes::from(json)),
            start: self.start,
            pending: None,
        })
    }
}

/// Handle one `POST /agent-upgrade`. Journals exactly one line per request,
/// plus one line if the deferred start fails after the reply.
pub async fn run(
    state: &AppState,
    headers: &HeaderMap,
    body: Body,
) -> Result<AcceptedReply, Refusal> {
    let outcome = run_inner(state, headers, body).await;
    match &outcome {
        Ok(reply) => {
            let a = reply.accepted();
            state.upgrade.journal(&format!(
                "accepted sha256={} from={} to={} unit={}",
                a.sha256, a.from_version, a.to_version, a.unit
            ))
        }
        Err(r) => state.upgrade.journal(&journal_line(r)),
    }
    outcome
}

fn journal_line(r: &Refusal) -> String {
    format!("refused {}: {} code={}", r.status(), r.reason(), r.code())
}

async fn run_inner(
    state: &AppState,
    headers: &HeaderMap,
    body: Body,
) -> Result<AcceptedReply, Refusal> {
    let cfg = &state.upgrade;

    // 1. Operator credential only, and only one that is not also a paired
    //    credential. The token is compared by the same constant-time helper
    //    the WebSocket gate uses and is never logged.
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
    match state.authenticate_operator(Some(token)) {
        OperatorAuth::Operator => {}
        OperatorAuth::ReadOnly => return Err(Refusal::ReadOnly),
        OperatorAuth::Missing => return Err(Refusal::NotOperator),
    }

    // 2. Platform: a transient user unit is Linux-only. Pinned precedence:
    //    platform (501) before the opt-in flag (403).
    if !cfg.platform_supported {
        return Err(Refusal::UnsupportedPlatform);
    }

    // 3. Opt-in gate. Nothing below this point happens while it is off.
    if !cfg.enabled {
        return Err(Refusal::Disabled);
    }

    // 4. Headers, inside the stable domain the client also enforces.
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

    // 5. Admission is a refusal, never a queue: a second request while the
    //    first holds the lock is 409 immediately. The guard is not tied to
    //    this future alone: it travels into every blocking step below and
    //    into the deferred start, so cancelling the request cannot release
    //    admission while filesystem work or cleanup is still in flight.
    let lock = state
        .upgrade_lock
        .clone()
        .try_lock_owned()
        .map_err(|_| Refusal::Busy)?;

    // 6. Supervisor state: active is busy, unknown is busy (fail closed). Only
    //    a state we could actually read as inactive admits the request.
    let probe = cfg.clone();
    let state_now = tokio::task::spawn_blocking(move || unit_state(&probe))
        .await
        .unwrap_or(UnitState::Unknown);
    match state_now {
        UnitState::Inactive => {}
        UnitState::Active => return Err(Refusal::Busy),
        UnitState::Unknown => return Err(Refusal::StateUnknown),
        // A masked unit is an administrator's policy decision, so it is
        // unsupported here (501) rather than a queueing or staging problem.
        UnitState::Masked => {
            return Err(Refusal::UnsupportedManager(
                ManagerDiagnostic::PolicyRefused,
            ));
        }
    }

    // 7. No downgrade, and no same-version push: refused before the manager is
    //    touched and before a byte of the body is read.
    if !is_newer(&to_version, &state.agent_version) {
        return Err(Refusal::NotNewer);
    }

    // 8. Manager class: a host that cannot take a transient unit answers 501
    //    (the client falls back to the notice) and an operational manager
    //    fault answers 500, both before the body is read.
    let probe = cfg.clone();
    match tokio::task::spawn_blocking(move || probe_manager(&probe))
        .await
        .unwrap_or(Err(Refusal::UnitStart(ManagerDiagnostic::StartFailed)))
    {
        Ok(()) => {}
        Err(r) => return Err(r),
    }

    // 9. One owned buffer: the body, and nothing else, is the archive. The
    //    guard is still held here. Cancelling during the read drops it with
    //    nothing created, so a later request is admitted.
    let archive = read_body(body).await?;
    if sha256_hex(&archive) != sha256 {
        return Err(Refusal::Archive("sha256 mismatch"));
    }

    // 10. Verify that buffer and stage the six members from it. Blocking work:
    //     gzip, tar, sha256 and writes must not stall the metrics runtime. The
    //     admission guard travels *into* the blocking task with the bytes, so
    //     cancelling this future cannot release admission while the staging
    //     tree is being created: the task finishes, the armed tree is dropped
    //     (which removes it), and only then is the lock released.
    let state_dir = cfg.state_dir.clone();
    let staging = state_dir
        .join(UPDATES_DIR)
        .join(format!("staging-{to_version}-{sha256}"));
    let mut admitted: Admitted = {
        let (state_dir, staging, version) =
            (state_dir.clone(), staging.clone(), to_version.clone());
        match tokio::task::spawn_blocking(move || {
            match stage(&archive, &state_dir, &staging, &version) {
                Ok(tree) => Ok(Admitted::new(tree, lock)),
                Err(r) => Err(r),
            }
        })
        .await
        {
            Ok(Ok(admitted)) => admitted,
            Ok(Err(r)) => return Err(r),
            // The blocking task did not return: it dropped the tree and the
            // guard on its way out, so nothing is left to hand over.
            Err(_) => return Err(Refusal::Staging),
        }
    };

    // 11. Prune older staged packages, never the tree the unit will run. Same
    //     admission rule: the guard goes into the blocking task and comes back
    //     with the tree it protects.
    {
        let (updates, protect) = (state_dir.join(UPDATES_DIR), staging.clone());
        admitted = match tokio::task::spawn_blocking(move || {
            let _ = prune(&updates, &protect, MAX_UPDATE_ENTRIES);
            admitted
        })
        .await
        {
            Ok(admitted) => admitted,
            Err(_) => return Err(Refusal::Staging),
        };
    }

    // 12. The tree and its admission guard travel into the deferred start, so
    //     the lock is released only once the unit owns that tree or the tree
    //     has been removed.
    Ok(AcceptedReply {
        accepted: Accepted {
            from_version: state.agent_version.clone(),
            to_version,
            sha256,
            unit: UNIT.to_string(),
        },
        start: Some(StartPlan {
            cfg: cfg.clone(),
            admitted,
        }),
    })
}

/// Read `body` into one owned buffer, enforcing [`MAX_ARCHIVE_BYTES`]. A body
/// that breaks while still under the cap is a broken upload (`400`), never
/// `413`: only the cap produces "package too large".
pub async fn read_body(body: Body) -> Result<Vec<u8>, Refusal> {
    let mut buf: Vec<u8> = Vec::new();
    let mut stream = body.into_data_stream();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|_| Refusal::BadBody)?;
        if buf.len() + chunk.len() > MAX_ARCHIVE_BYTES {
            return Err(Refusal::TooLarge);
        }
        buf.extend_from_slice(&chunk);
    }
    Ok(buf)
}

// ------------------------------------------------------- deferred unit start

/// Everything the deferred start needs, carried by the response body so that a
/// dropped response cleans up exactly like a dropped request.
struct StartPlan {
    cfg: UpgradeConfig,
    /// The staged tree and the admission lock, as one value: the tree is
    /// removed before the lock is released, on every path.
    admitted: Admitted,
}

/// The staged tree together with the admission lock that protects it.
///
/// The field order is the guarantee, so do not reorder it: dropping this value
/// removes the staged tree first and releases admission second. The lock is
/// therefore never free while the tree exists outside a started unit.
struct Admitted {
    tree: StagedTree,
    _lock: tokio::sync::OwnedMutexGuard<()>,
}

impl Admitted {
    fn new(tree: StagedTree, lock: tokio::sync::OwnedMutexGuard<()>) -> Self {
        Self { tree, _lock: lock }
    }

    /// The staged `install-agent.sh` the transient unit execs.
    fn installer(&self) -> PathBuf {
        self.tree.dir.join("install-agent.sh")
    }
}

/// The response body: the JSON chunk, then the unit start, then the end.
struct HandoffStream {
    chunk: Option<Bytes>,
    start: Option<StartPlan>,
    pending: Option<tokio::task::JoinHandle<Result<(), Refusal>>>,
}

impl Stream for HandoffStream {
    type Item = Result<Bytes, std::io::Error>;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = self.get_mut();

        // First poll: hand the JSON to the transport. Nothing has started yet.
        if let Some(chunk) = this.chunk.take() {
            return Poll::Ready(Some(Ok(chunk)));
        }

        // Second poll: the transport has taken the JSON chunk, so the unit may
        // now start. The blocking child process runs off the async runtime,
        // and it owns the staged tree and the admission lock while it runs:
        // a dropped body cannot release admission before the start resolves.
        if let Some(plan) = this.start.take() {
            this.pending = Some(tokio::task::spawn_blocking(move || {
                let StartPlan { cfg, mut admitted } = plan;
                let installer = admitted.installer();
                match start_unit(&cfg, &installer) {
                    Ok(()) => {
                        // The unit owns the tree now; the lock drops after
                        // this, which is the boundary the contract names.
                        admitted.tree.disarm();
                        Ok(())
                    }
                    Err(r) => {
                        cfg.journal(&format!(
                            "start after reply failed: status={} reason={} code={}",
                            r.status(),
                            r.reason(),
                            r.code()
                        ));
                        // The tree is removed, then the lock released.
                        Err(r)
                    }
                }
            }));
        }

        if let Some(handle) = this.pending.as_mut() {
            match Pin::new(handle).poll(cx) {
                Poll::Ready(joined) => {
                    this.pending = None;
                    match joined {
                        Ok(Ok(())) => Poll::Ready(None),
                        // A start failure cannot change a status already
                        // handed to the transport; it ends the body with an
                        // error instead, which a chunked client reads as a
                        // transport failure (the `500` disposition).
                        _ => Poll::Ready(Some(Err(std::io::Error::other(
                            "upgrade unit did not start",
                        )))),
                    }
                }
                Poll::Pending => Poll::Pending,
            }
        } else {
            Poll::Ready(None)
        }
    }
}

// ------------------------------------------------------------- archive work

struct Member {
    name: String,
    data: Vec<u8>,
}

/// A staged package tree that is removed if the request or the response is
/// dropped before the unit owns it. `disarm` is called only after
/// `systemd-run` accepted the unit.
pub struct StagedTree {
    dir: PathBuf,
    armed: bool,
}

impl StagedTree {
    fn armed(dir: PathBuf) -> Self {
        Self { dir, armed: true }
    }

    /// The unit now owns the tree: leave it for the installer.
    pub fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for StagedTree {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        // Never release admission silently with the tree still on disk: retry
        // the removal, and if it still fails leave a marker that the next
        // admission must clear (or refuse) before it stages anything.
        for attempt in 0..5u32 {
            match std::fs::remove_dir_all(&self.dir) {
                Ok(()) => return,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => return,
                Err(_) if attempt < 4 => std::thread::sleep(std::time::Duration::from_millis(20)),
                Err(e) => {
                    // The marker is the only durable record that a tree
                    // survived. If it cannot be written, say so: a silent
                    // failure here is exactly the state the reviewer rejected.
                    let recorded = match self.dir.parent() {
                        Some(parent) => std::fs::write(
                            parent.join(CLEANUP_FAILED_MARKER),
                            self.dir.to_string_lossy().as_bytes(),
                        )
                        .is_ok(),
                        None => false,
                    };
                    if !recorded {
                        eprintln!(
                            "ebbtop-agent: agent-upgrade: staging cleanup marker could not be written"
                        );
                    }
                    eprintln!("ebbtop-agent: agent-upgrade: staging cleanup failed: {e}");
                    return;
                }
            }
        }
    }
}

/// Test-only pause inside [`stage`], so a request can be cancelled while the
/// blocking stage is genuinely in progress (the staging directory exists, the
/// members are not written yet). It is armed for one staging path and consumed
/// by the first `stage` that matches it, so unrelated tests never block.
#[cfg(test)]
mod stage_gate {
    use std::path::{Path, PathBuf};
    use std::sync::{Arc, Condvar, Mutex};

    use tokio::sync::Notify;

    #[derive(Default)]
    pub struct StageGate {
        entered: Mutex<bool>,
        release: Mutex<bool>,
        released: Condvar,
        notify: Notify,
    }

    impl StageGate {
        /// Blocking side: report that the stage is in flight and wait.
        fn pause(&self) {
            *self.entered.lock().unwrap() = true;
            self.notify.notify_waiters();
            let mut released = self.release.lock().unwrap();
            while !*released {
                released = self.released.wait(released).unwrap();
            }
        }

        /// Async side: resolve once the blocking stage has reached the gate.
        pub async fn entered(&self) {
            loop {
                if *self.entered.lock().unwrap() {
                    return;
                }
                self.notify.notified().await;
            }
        }

        /// Let the paused stage continue.
        pub fn release(&self) {
            *self.release.lock().unwrap() = true;
            self.released.notify_all();
        }
    }

    static GATE: Mutex<Option<(PathBuf, Arc<StageGate>)>> = Mutex::new(None);

    /// Arm the gate for `staging`; the next `stage` into that path pauses.
    pub fn arm(staging: &Path) -> Arc<StageGate> {
        let gate = Arc::new(StageGate::default());
        *GATE.lock().unwrap() = Some((staging.to_path_buf(), gate.clone()));
        gate
    }

    pub(super) fn pause(staging: &Path) {
        let gate = {
            let mut armed = GATE.lock().unwrap();
            match armed.as_ref() {
                Some((path, _)) if path == staging => armed.take().map(|(_, gate)| gate),
                _ => None,
            }
        };
        if let Some(gate) = gate {
            gate.pause();
        }
    }
}

/// Verify the pushed bytes and write the six members into `staging`.
///
/// Order matters: a path member is reported as such, then the framing, then
/// the member set, then the archive's own `SHA256SUMS`, then `BUILD`. Nothing
/// is written until every check passes, and the tree is armed as soon as it
/// exists so a later refusal (custody included) leaves nothing behind.
pub fn stage(
    archive: &[u8],
    state_dir: &Path,
    staging: &Path,
    version: &str,
) -> Result<StagedTree, Refusal> {
    let members = parse_members(archive)?;
    verify_members(&members, version)?;

    let updates = state_dir.join(UPDATES_DIR);
    ensure_private_dir(&updates)?;
    // A previous request whose cleanup could not remove its tree left this
    // marker. Clear it only once the tree it names is really gone; staging
    // over a tree we could not delete is what this refuses.
    let marker = updates.join(CLEANUP_FAILED_MARKER);
    match std::fs::read_to_string(&marker) {
        // No marker: the normal case.
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        // A marker that exists but cannot be read is not "no marker": we
        // cannot prove the tree is gone, so refuse.
        Err(_) => return Err(Refusal::Staging),
        Ok(text) => {
            let leftover = std::path::PathBuf::from(text.trim());
            // A marker naming anything outside the state tree is not ours.
            if !leftover.starts_with(state_dir) {
                return Err(Refusal::Staging);
            }
            let _ = std::fs::remove_dir_all(&leftover);
            if leftover.exists() {
                return Err(Refusal::Staging);
            }
            // The marker may only go once the tree it names is really gone, and
            // a marker that cannot be removed is an unknown state.
            std::fs::remove_file(&marker).map_err(|_| Refusal::Staging)?;
        }
    }
    // Check the chain above the staging directory before this request touches
    // anything inside it. `check_private_dir` just made `updates/` 0700, so it
    // carries the agent's uid and can serve as the reference.
    check_custody(&updates, state_dir)?;
    if staging.exists() {
        std::fs::remove_dir_all(staging).map_err(|_| Refusal::Staging)?;
    }
    // Arm the tree before the directory exists: `create_private_dir` creates it
    // and then runs a fallible verification and chmod, so an early return there
    // must still remove what it made.
    let tree = StagedTree::armed(staging.to_path_buf());
    create_private_dir(staging)?;
    // And check the tree itself: `staging`, `updates/` and every directory up
    // to and including the state directory must be owned by this process and
    // must not be group- or other-writable. The tree is armed above, so a
    // refusal here removes it again.
    check_custody(staging, state_dir)?;
    #[cfg(test)]
    stage_gate::pause(staging);

    for m in &members {
        write_member(staging, m)?;
    }
    Ok(tree)
}

/// Parse the gzip stream and the ustar members out of the same bytes that were
/// hashed. Complete framing is required: two end-of-archive zero records, only
/// zero padding after them, and a gzip stream that ends cleanly.
fn parse_members(archive: &[u8]) -> Result<Vec<Member>, Refusal> {
    let mut r = flate2::read::MultiGzDecoder::new(archive);
    let mut members: Vec<Member> = Vec::new();
    let mut total: u64 = 0;

    loop {
        let mut block = [0u8; 512];
        match r.read_exact(&mut block) {
            Ok(()) => {}
            // A stream that ends before the end-of-archive record is not a
            // complete tar file, however many members it carried.
            Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => {
                return Err(Refusal::Archive("framing"));
            }
            Err(_) => return Err(Refusal::Archive("unreadable archive")),
        }
        if block.iter().all(|b| *b == 0) {
            return finish_framing(&mut r, members);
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
        // Regular files only: no directories, links, PAX or GNU long names.
        if !matches!(block[156], b'0' | 0) {
            return Err(Refusal::Archive("member set"));
        }
        // Base-256 (GNU) sizes are not the published format and would let the
        // size field escape the octal parse below.
        if block[124] & 0x80 != 0 {
            return Err(Refusal::Archive("framing"));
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
}

/// The end-of-archive record is two zero records; a real release pads the
/// archive with further zeros to a 10240-byte record. Anything else after the
/// record, more zero padding than [`MAX_FRAMING_PADDING`], and a gzip stream
/// that does not end cleanly, is a refusal.
fn finish_framing(r: &mut impl Read, members: Vec<Member>) -> Result<Vec<Member>, Refusal> {
    let mut second = [0u8; 512];
    r.read_exact(&mut second)
        .map_err(|_| Refusal::Archive("framing"))?;
    if second.iter().any(|b| *b != 0) {
        return Err(Refusal::Archive("framing"));
    }
    // The two records above are the record; what follows is padding, and it is
    // capped. Without the cap a body could spend the whole 16 MiB budget on a
    // zero tail that no release ever writes.
    let mut padding: u64 = 0;
    let mut rest = [0u8; 512];
    loop {
        match r.read(&mut rest) {
            Ok(0) => break,
            Ok(n) if rest[..n].iter().all(|b| *b == 0) => {
                padding = padding.saturating_add(n as u64);
                if padding > MAX_FRAMING_PADDING {
                    return Err(Refusal::Archive("framing"));
                }
            }
            // Trailing bytes after the end-of-archive record, or a gzip
            // trailer/deflate stream that did not finish: both are refusals.
            _ => return Err(Refusal::Archive("framing")),
        }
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

/// Write one verified member with an explicit mode: the two executables 0755
/// (the unit execs `install-agent.sh`), the rest 0644. Every failure,
/// including the permission change, is a refusal.
fn write_member(staging: &Path, m: &Member) -> Result<(), Refusal> {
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
    f.write_all(&m.data).map_err(|_| Refusal::Staging)?;
    f.sync_all().map_err(|_| Refusal::Staging)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode))
            .map_err(|_| Refusal::Staging)?;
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

/// Create `dir` (and any missing parents) 0700 and verify the result. Fails
/// closed: a directory that is a file, that is group- or other-writable, or
/// whose mode does not come out 0700 is a refusal.
fn ensure_private_dir(dir: &Path) -> Result<(), Refusal> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(dir).map_err(|_| Refusal::Staging)?;
    check_private_dir(dir)
}

/// Create `staging` itself, exclusively: it must not already exist.
fn create_private_dir(dir: &Path) -> Result<(), Refusal> {
    let mut builder = std::fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(dir).map_err(|_| Refusal::Staging)?;
    check_private_dir(dir)
}

fn check_private_dir(dir: &Path) -> Result<(), Refusal> {
    let md = std::fs::metadata(dir).map_err(|_| Refusal::Staging)?;
    if !md.is_dir() {
        return Err(Refusal::Staging);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if md.permissions().mode() & 0o022 != 0 {
            return Err(Refusal::Staging);
        }
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
            .map_err(|_| Refusal::Staging)?;
        let after = std::fs::metadata(dir).map_err(|_| Refusal::Staging)?;
        if after.permissions().mode() & 0o077 != 0 {
            return Err(Refusal::Staging);
        }
    }
    Ok(())
}

/// Fail-closed custody for the whole staging chain: every directory from
/// `staging` up to and including `state_dir` must be a directory owned by the
/// agent's uid and must not be group- or other-writable. `staging` was just
/// created by this process, so its uid is the agent's uid.
///
/// The state directory is the top of the chain: it roots `updates/`, so an
/// ancestor above it is not something this endpoint may stage through, while
/// an unsafe `state_dir` (an overridden state root, a world-writable
/// intermediate) is exactly the case the manager would resolve by pathname
/// after this request.
#[cfg(unix)]
fn check_custody(staging: &Path, state_dir: &Path) -> Result<(), Refusal> {
    use std::os::unix::fs::MetadataExt;
    use std::os::unix::fs::PermissionsExt;

    if !staging.starts_with(state_dir) {
        return Err(Refusal::Staging);
    }
    let owner = std::fs::metadata(staging)
        .map_err(|_| Refusal::Staging)?
        .uid();
    let mut current = Some(staging);
    while let Some(dir) = current {
        let md = std::fs::metadata(dir).map_err(|_| Refusal::Staging)?;
        if !md.is_dir() || md.uid() != owner || md.permissions().mode() & 0o022 != 0 {
            return Err(Refusal::Staging);
        }
        if dir == state_dir {
            return Ok(());
        }
        current = dir.parent();
    }
    // The state directory was never reached: this is not the agent's tree.
    Err(Refusal::Staging)
}

#[cfg(not(unix))]
fn check_custody(_staging: &Path, _state_dir: &Path) -> Result<(), Refusal> {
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

/// Map child stderr onto the allowlist. This is the only place child output is
/// read, and it is never copied anywhere: only the returned code can appear in
/// a reply or a journal line.
pub fn classify_manager_failure(stderr: &str) -> ManagerDiagnostic {
    let s = stderr.to_ascii_lowercase();
    let has = |needles: &[&str]| needles.iter().any(|n| s.contains(n));

    if has(&[
        "failed to connect to bus",
        "no medium found",
        "connection refused",
        "transport endpoint is not connected",
        "no such file or directory",
        "command not found",
    ]) {
        return ManagerDiagnostic::NotAvailable;
    }
    if has(&[
        "access denied",
        "permission denied",
        "not permitted",
        "operation not permitted",
        "interactive authentication required",
        "polkit",
        "authentication is required",
        "masked",
    ]) {
        return ManagerDiagnostic::PolicyRefused;
    }
    if has(&[
        "unknown option",
        "unrecognized option",
        "invalid option",
        "unknown command",
        "unknown operation",
        "unexpected argument",
    ]) {
        return ManagerDiagnostic::OptionUnsupported;
    }
    if has(&[
        "transient units are not supported",
        "not supported",
        "unsupported",
        "no such method",
        "not implemented",
    ]) {
        return ManagerDiagnostic::TransientUnsupported;
    }
    ManagerDiagnostic::StartFailed
}

/// Classify the user manager before the reply: the capability and policy
/// classes answer `501` (the client falls back to the notice), an operational
/// fault answers `500` (retryable), and a manager that is reachable and new
/// enough lets the push continue.
///
/// The probe is a read-only manager property read: it creates no unit, so the
/// endpoint still starts exactly one transient unit per accepted request.
pub fn probe_manager(cfg: &UpgradeConfig) -> Result<(), Refusal> {
    let mut cmd = Command::new("systemctl");
    apply_tool_path(&mut cmd, cfg);
    cmd.args(["--user", "show", "--property=Version", "--value"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    match cmd.output() {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            Err(ManagerDiagnostic::NotAvailable.refusal())
        }
        Err(_) => Err(ManagerDiagnostic::StartFailed.refusal()),
        Ok(out) if !out.status.success() => {
            let stderr = String::from_utf8_lossy(&out.stderr);
            Err(classify_manager_failure(&stderr).refusal())
        }
        Ok(out) => {
            let text = String::from_utf8_lossy(&out.stdout);
            match systemd_major(text.trim()) {
                Some(v) if v >= MIN_SYSTEMD_VERSION => Ok(()),
                Some(_) => Err(ManagerDiagnostic::SystemdTooOld.refusal()),
                // A manager that answers nothing we can read is not one we can
                // schedule through.
                None => Err(ManagerDiagnostic::StartFailed.refusal()),
            }
        }
    }
}

/// `259.9-0ubuntu0.1` → `259`.
fn systemd_major(text: &str) -> Option<u32> {
    let digits: String = text.chars().take_while(|c| c.is_ascii_digit()).collect();
    if digits.is_empty() {
        return None;
    }
    digits.parse::<u32>().ok()
}

/// The supervisor state, read from the manager rather than guessed. `Unknown`
/// covers a probe that cannot run, cannot answer, or answers something this
/// module does not recognise; it is never treated as inactive.
pub fn unit_state(cfg: &UpgradeConfig) -> UnitState {
    let mut cmd = Command::new("systemctl");
    apply_tool_path(&mut cmd, cfg);
    cmd.args([
        "--user",
        "show",
        "--property=ActiveState",
        "--property=LoadState",
        UNIT_SERVICE,
    ])
    .stdin(Stdio::null())
    .stdout(Stdio::piped())
    .stderr(Stdio::null());
    let Ok(out) = cmd.output() else {
        return UnitState::Unknown;
    };
    if !out.status.success() {
        return UnitState::Unknown;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let mut load = None;
    let mut active = None;
    for line in text.lines() {
        if let Some(v) = line.strip_prefix("LoadState=") {
            load = Some(v.trim());
        }
        if let Some(v) = line.strip_prefix("ActiveState=") {
            active = Some(v.trim());
        }
    }
    match (load, active) {
        // An operator masked the unit: policy, not a state to schedule through.
        (Some("masked"), _) => UnitState::Masked,
        // A unit that has never existed, or one that finished and was
        // collected, is idle.
        (Some("not-found"), _) => UnitState::Inactive,
        (_, Some("inactive" | "failed")) => UnitState::Inactive,
        (
            Some("loaded"),
            Some("active" | "activating" | "reloading" | "deactivating" | "maintenance"),
        ) => UnitState::Active,
        _ => UnitState::Unknown,
    }
}

/// Start exactly one transient unit:
///
/// ```text
/// systemd-run --user --unit=ebbtop-agent-upgrade --collect \
///   <staging>/install-agent.sh --update --prebuilt
/// ```
///
/// `--collect` keeps a finished run from lingering as a failed unit, and the
/// missing `--wait`/`--pipe` is deliberate: the HTTP reply must flush before
/// the installer stops the agent. There is no timer: the caller invokes this
/// only after the response bytes have been handed to the transport.
pub fn start_unit(cfg: &UpgradeConfig, installer: &Path) -> Result<(), Refusal> {
    let mut cmd = Command::new("systemd-run");
    apply_tool_path(&mut cmd, cfg);
    cmd.arg("--user")
        .arg(format!("--unit={UNIT}"))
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
            let stderr = String::from_utf8_lossy(&out.stderr);
            Err(classify_manager_failure(&stderr).refusal())
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            Err(ManagerDiagnostic::NotAvailable.refusal())
        }
        Err(_) => Err(ManagerDiagnostic::StartFailed.refusal()),
    }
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
    use std::time::Duration;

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

        /// The uncompressed tar stream for this package.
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

    fn tmp() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        // The agent's state directory is private to its user. A temp dir under
        // a group-writable parent can inherit a group ACL here, so pin 0700:
        // this is the chain custody is checked against.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        dir
    }

    /// Stage `bytes` into a fresh `updates/` under `dir`, as production does.
    fn stage_into(dir: &Path, bytes: &[u8], version: &str) -> Result<StagedTree, Refusal> {
        let updates = dir.join(UPDATES_DIR);
        let staging = updates.join(format!("staging-{version}"));
        stage(bytes, dir, &staging, version)
    }

    /// A directory of fake tools; every invocation appends one line per argv
    /// element followed by `===`.
    fn fake_tool(dir: &Path, name: &str, body: &str) -> PathBuf {
        let tools = dir.join("tools");
        std::fs::create_dir_all(&tools).unwrap();
        let path = tools.join(name);
        std::fs::write(&path, body).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        tools
    }

    fn cfg_for(dir: &Path, tools: Option<PathBuf>) -> UpgradeConfig {
        UpgradeConfig {
            enabled: true,
            platform_supported: true,
            state_dir: dir.to_path_buf(),
            tool_path: tools,
            events: Arc::new(Mutex::new(Vec::new())),
        }
    }

    fn invocations(log: &Path) -> Vec<Vec<String>> {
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

    // --------------------------------------------------------- version domain

    #[test]
    fn the_version_domain_is_the_stable_domain_the_client_enforces() {
        // Table from the correction card, plus the edges of the domain.
        let admitted = ["0.5.1", "0.5.1.0", "0.5", "v0.5.1", "0.5.1.2"];
        for raw in admitted {
            assert_eq!(
                normalize_version(raw).as_deref(),
                Some(raw.strip_prefix('v').unwrap_or(raw)),
                "{raw} is inside the stable domain"
            );
        }
        let refused = [
            "0.5.1-rc.1",   // pre-release
            "v0.5.1-rc1",   // pre-release behind the tag prefix
            "0.5.1.2.3",    // five components
            "1",            // one component
            "1.2.3.4.5.6",  // six components
            "",             // empty
            "v",            // bare prefix
            "0..1",         // empty component
            ".0.1",         // leading dot
            "0.5.1+meta",   // build metadata
            "0.5.1/../..",  // path characters
            "1.1234567890", // component over nine digits
            "dev",          // not numeric
        ];
        for raw in refused {
            assert_eq!(normalize_version(raw), None, "{raw} must be refused");
        }
    }

    #[test]
    fn missing_components_count_as_zero() {
        assert!(is_newer("0.5.1", "0.5.0"));
        // 0.5.1.0 and 0.5.1 are the same version, not a newer one.
        assert!(!is_newer("0.5.1.0", "0.5.1"));
        assert!(is_newer("0.5.1.1", "0.5.1"));
        assert!(is_newer("0.6", "0.5.9"));
        assert!(!is_newer("0.5", "0.5.0"));
        assert!(!is_newer("0.5.0", "0.5"));
        assert!(!is_newer("0.4.9", "0.5.0"));
        assert!(!is_newer("nope", "0.5.0"));
        assert!(!is_newer("0.5.1", "nope"));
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
    fn the_wire_names_are_pinned() {
        // A one-character slip here is invisible to the client and refuses
        // every real push, so the contract names are asserted literally.
        assert_eq!(UPGRADE_PATH, "/agent-upgrade");
        assert_eq!(HEADER_VERSION, "x-ebbtop-target-version");
        assert_eq!(HEADER_SHA256, "x-ebbtop-sha256");
        assert_eq!(UNIT, "ebbtop-agent-upgrade");
        assert_eq!(UNIT_SERVICE, "ebbtop-agent-upgrade.service");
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
        assert_eq!(Refusal::BadBody.status(), 400);
        assert_eq!(Refusal::Disabled.status(), 403);
        assert_eq!(Refusal::ReadOnly.status(), 403);
        assert_eq!(Refusal::NotOperator.status(), 403);
        assert_eq!(Refusal::NotNewer.status(), 409);
        assert_eq!(Refusal::Busy.status(), 409);
        assert_eq!(Refusal::StateUnknown.status(), 409);
        assert_eq!(Refusal::TooLarge.status(), 413);
        assert_eq!(Refusal::Archive("member set").status(), 422);
        assert_eq!(Refusal::Archive("framing").status(), 422);
        assert_eq!(Refusal::Staging.status(), 500);
        assert_eq!(
            Refusal::UnitStart(ManagerDiagnostic::StartFailed).status(),
            500
        );
        assert_eq!(Refusal::UnsupportedPlatform.status(), 501);
        // Wire reasons are stable and carry no token material.
        assert_eq!(Refusal::Disabled.reason(), "remote upgrade disabled");
        assert_eq!(Refusal::ReadOnly.reason(), "read-only token scope");
        assert_eq!(Refusal::BadBody.reason(), "incomplete request body");
        assert_eq!(Refusal::NotNewer.reason(), "target version is not newer");
        assert_eq!(Refusal::Busy.reason(), "upgrade already in progress");
        assert_eq!(Refusal::StateUnknown.reason(), "upgrade state unknown");
        assert_eq!(Refusal::TooLarge.reason(), "package too large");
        assert_eq!(
            Refusal::Archive("framing").reason(),
            "archive refused: framing"
        );
        assert_eq!(Refusal::Staging.reason(), "staging failed");
        assert_eq!(
            Refusal::UnsupportedManager(ManagerDiagnostic::PolicyRefused).reason(),
            "unsupported manager"
        );
        assert_eq!(
            Refusal::UnsupportedManager(ManagerDiagnostic::PolicyRefused).status(),
            501
        );
    }

    // ------------------------------------------------------ manager allowlist

    #[test]
    fn a_manager_that_cannot_take_transient_units_is_unsupported() {
        // Capability class: 501, so the client falls back to the notice.
        for stderr in [
            "systemd-run: unrecognized option '--collect'",
            "Unknown operation",
            "Failed to connect to bus: No medium found",
            "Transient units are not supported on this system",
            "No such file or directory",
        ] {
            let d = classify_manager_failure(stderr);
            assert_eq!(d.class(), ManagerClass::Unsupported, "{stderr}: {d:?}");
            assert_eq!(d.refusal().status(), 501, "{stderr}");
            assert_eq!(d.refusal().reason(), "unsupported manager", "{stderr}");
        }
    }

    #[test]
    fn a_policy_refusal_is_unsupported_with_its_own_code() {
        for stderr in [
            "Access denied",
            "Interactive authentication required",
            "polkit: authorization required",
            "Unit ebbtop-agent-upgrade.service is masked",
        ] {
            let d = classify_manager_failure(stderr);
            assert_eq!(d, ManagerDiagnostic::PolicyRefused, "{stderr}");
            assert_eq!(d.class(), ManagerClass::Unsupported);
            assert_eq!(d.refusal().status(), 501, "{stderr}");
            assert_eq!(d.code(), "manager-policy-refused");
        }
    }

    #[test]
    fn an_operational_start_failure_stays_500() {
        for stderr in [
            "Job for ebbtop-agent-upgrade.service failed because the control process exited",
            "Failed to start transient service unit: Transaction is destructive",
            "",
        ] {
            let d = classify_manager_failure(stderr);
            assert_eq!(d, ManagerDiagnostic::StartFailed, "{stderr}");
            assert_eq!(d.class(), ManagerClass::Operational);
            assert_eq!(d.refusal().status(), 500, "{stderr}");
            assert_eq!(d.refusal().reason(), "upgrade unit did not start");
        }
    }

    #[test]
    fn the_journal_records_a_code_and_never_child_output() {
        // A diagnostic that carries something a child could have printed: the
        // journal line keeps the code and drops every byte of the text.
        let leaked = "/home/operator/.config/ebbtop/token=deadbeef";
        let d = classify_manager_failure(leaked);
        let line = journal_line(&d.refusal());
        assert!(line.contains(d.code()), "{line}");
        assert!(!line.contains("deadbeef"), "{line}");
        assert!(!line.contains("/home/operator"), "{line}");

        // The same holds for a start failure carrying arbitrary stderr.
        let tools = tmp();
        let log = tools.path().join("argv.log");
        let dir = tools.path();
        let body = format!(
            "#!/bin/sh\n{{ for a in \"$@\"; do printf '%s\\n' \"$a\"; done; printf '===\\n'; }} >> {}\nprintf '%s\\n' '{}' >&2\nexit 1\n",
            log.display(),
            "/home/operator/.config/ebbtop/token=deadbeef"
        );
        let bins = fake_tool(dir, "systemd-run", &body);
        let cfg = cfg_for(dir, Some(bins));
        let err = start_unit(&cfg, &dir.join("install-agent.sh")).unwrap_err();
        assert_eq!(err.status(), 500);
        let line = journal_line(&err);
        assert!(!line.contains("deadbeef"), "{line}");
        assert!(!line.contains("/home/operator"), "{line}");
    }

    // ------------------------------------------------------------ supervisor

    #[test]
    fn the_supervisor_state_is_distinguished_from_unknown() {
        let dir = tmp();
        // An active unit.
        let tools = fake_tool(
            dir.path(),
            "systemctl",
            "#!/bin/sh\nprintf 'LoadState=loaded\\nActiveState=activating\\n'\nexit 0\n",
        );
        assert_eq!(
            unit_state(&cfg_for(dir.path(), Some(tools))),
            UnitState::Active
        );

        // A unit that never existed, and one that finished and was collected.
        let tools = fake_tool(
            dir.path(),
            "systemctl",
            "#!/bin/sh\nprintf 'LoadState=not-found\\nActiveState=inactive\\n'\nexit 0\n",
        );
        assert_eq!(
            unit_state(&cfg_for(dir.path(), Some(tools))),
            UnitState::Inactive
        );
        let tools = fake_tool(
            dir.path(),
            "systemctl",
            "#!/bin/sh\nprintf 'LoadState=loaded\\nActiveState=inactive\\n'\nexit 0\n",
        );
        assert_eq!(
            unit_state(&cfg_for(dir.path(), Some(tools))),
            UnitState::Inactive
        );

        // A probe that cannot run, or answers something unrecognised, is
        // unknown: never inactive.
        // Masked by an operator: policy, distinguished from idle.
        let tools = fake_tool(
            dir.path(),
            "systemctl",
            "#!/bin/sh\nprintf 'LoadState=masked\\nActiveState=inactive\\n'\nexit 0\n",
        );
        assert_eq!(
            unit_state(&cfg_for(dir.path(), Some(tools))),
            UnitState::Masked
        );

        let tools = fake_tool(dir.path(), "systemctl", "#!/bin/sh\nexit 1\n");
        assert_eq!(
            unit_state(&cfg_for(dir.path(), Some(tools))),
            UnitState::Unknown
        );
        let tools = fake_tool(
            dir.path(),
            "systemctl",
            "#!/bin/sh\nprintf 'nonsense\\n'\nexit 0\n",
        );
        assert_eq!(
            unit_state(&cfg_for(dir.path(), Some(tools))),
            UnitState::Unknown
        );
    }

    #[test]
    fn the_manager_probe_separates_capability_policy_and_operation() {
        let dir = tmp();

        // Reachable and new enough.
        let tools = fake_tool(
            dir.path(),
            "systemctl",
            "#!/bin/sh\nprintf '259.9-0ubuntu0.1\\n'\nexit 0\n",
        );
        assert_eq!(probe_manager(&cfg_for(dir.path(), Some(tools))), Ok(()));

        // Too old for --collect.
        let tools = fake_tool(
            dir.path(),
            "systemctl",
            "#!/bin/sh\nprintf '219\\n'\nexit 0\n",
        );
        let err = probe_manager(&cfg_for(dir.path(), Some(tools))).unwrap_err();
        assert_eq!(err.status(), 501);
        assert_eq!(err.code(), "manager-too-old");

        // No user manager at all: capability, 501.
        let tools = fake_tool(
            dir.path(),
            "systemctl",
            "#!/bin/sh\nprintf 'Failed to connect to bus: No medium found\\n' >&2\nexit 1\n",
        );
        let err = probe_manager(&cfg_for(dir.path(), Some(tools))).unwrap_err();
        assert_eq!(err.status(), 501);
        assert_eq!(err.code(), "manager-not-available");

        // Policy: 501 with its own code.
        let tools = fake_tool(
            dir.path(),
            "systemctl",
            "#!/bin/sh\nprintf 'Access denied\\n' >&2\nexit 1\n",
        );
        let err = probe_manager(&cfg_for(dir.path(), Some(tools))).unwrap_err();
        assert_eq!(err.status(), 501);
        assert_eq!(err.code(), "manager-policy-refused");

        // An operational fault in an otherwise reachable manager: 500.
        let tools = fake_tool(
            dir.path(),
            "systemctl",
            "#!/bin/sh\nprintf 'Failed to get properties: Connection timed out\\n' >&2\nexit 1\n",
        );
        let err = probe_manager(&cfg_for(dir.path(), Some(tools))).unwrap_err();
        assert_eq!(err.status(), 500);
        assert_eq!(err.code(), "manager-start-failed");
    }

    // --------------------------------------------------------------- archives

    #[test]
    fn a_leftover_that_could_not_be_removed_refuses_until_it_is_gone() {
        let dir = tmp();
        let pkg = Pkg::new("0.5.9");
        // What a failed cleanup leaves behind: a marker naming a tree that is
        // still there. A regular file is the smallest stand-in for a tree that
        // `remove_dir_all` cannot delete, which is the case that must refuse.
        let updates = dir.path().join(UPDATES_DIR);
        std::fs::create_dir_all(&updates).unwrap();
        // Production creates this directory 0700; a plain create_dir_all lets
        // it inherit the temp dir's group-writable ACL, which the custody rule
        // correctly refuses before this test can reach the marker.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&updates, std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        let leftover = updates.join("staging-old");
        std::fs::write(&leftover, b"not a directory").unwrap();
        std::fs::write(
            updates.join(CLEANUP_FAILED_MARKER),
            leftover.to_string_lossy().as_bytes(),
        )
        .unwrap();

        assert!(matches!(
            stage_into(dir.path(), &pkg.bytes(), "0.5.9"),
            Err(Refusal::Staging)
        ));
        assert!(
            updates.join(CLEANUP_FAILED_MARKER).exists(),
            "the marker must survive while the tree it names does"
        );

        // Once it can be removed, the next admission clears the marker and
        // stages normally.
        std::fs::remove_file(&leftover).unwrap();
        let mut tree = stage_into(dir.path(), &pkg.bytes(), "0.5.9").unwrap();
        tree.disarm();
        assert!(!updates.join(CLEANUP_FAILED_MARKER).exists());
    }

    #[test]
    fn a_valid_package_is_verified_and_staged() {
        let dir = tmp();
        let pkg = Pkg::new("0.5.9");
        // The guard owns the tree: dropping it would remove what we inspect.
        let mut tree = stage_into(dir.path(), &pkg.bytes(), "0.5.9").unwrap();

        let staging = dir.path().join(UPDATES_DIR).join("staging-0.5.9");
        let names: Vec<String> = std::fs::read_dir(&staging)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().to_string())
            .collect();
        assert_eq!(names.len(), PKG_MEMBERS.len());
        for want in PKG_MEMBERS {
            assert!(names.iter().any(|n| n == want), "{want} was not staged");
        }
        // Custody: every staged byte is the byte from the buffer that was
        // hashed and verified, not a re-read of some file on disk.
        for (name, data) in &pkg.members {
            let staged = std::fs::read(staging.join(name)).unwrap();
            assert_eq!(&staged, data, "{name} was not staged from the buffer");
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
            let dir_mode = std::fs::metadata(&staging).unwrap().permissions().mode() & 0o777;
            assert_eq!(dir_mode, 0o700, "the staged tree is private to the agent");
        }
        tree.disarm();
    }

    #[test]
    fn a_wrong_member_set_is_refused() {
        let dir = tmp();
        let pkg = Pkg::new("0.5.9").with("extra-note.txt", b"hello".to_vec());
        assert_eq!(
            stage_into(dir.path(), &pkg.bytes(), "0.5.9").err(),
            Some(Refusal::Archive("member set"))
        );

        // A package missing a member is refused the same way.
        let mut pkg = Pkg::new("0.5.9");
        pkg.members.retain(|(n, _)| n != "THIRD-PARTY-NOTICES");
        let updates = dir.path().join(UPDATES_DIR);
        assert_eq!(
            stage(&pkg.bytes(), dir.path(), &updates.join("s2"), "0.5.9").err(),
            Some(Refusal::Archive("member set"))
        );
    }

    #[test]
    fn a_path_member_is_refused() {
        let dir = tmp();
        let pkg = Pkg::new("0.5.9").with("sub/ebbtop-agent", b"x".to_vec());
        assert_eq!(
            stage_into(dir.path(), &pkg.bytes(), "0.5.9").err(),
            Some(Refusal::Archive("path member"))
        );
    }

    #[test]
    fn inner_sums_must_verify_the_members() {
        let dir = tmp();
        // Same member set, but SHA256SUMS lies about one member.
        let pkg = Pkg::new("0.5.9").with(
            "SHA256SUMS",
            format!(
                "{}  BUILD\n{}  ebbtop-agent\n{}  ebbtop-agent.service\n{}  THIRD-PARTY-NOTICES\n",
                "0".repeat(64),
                sha256_hex(b"\x7fELF fake agent binary"),
                sha256_hex(b"[Service]\nExecStart=%h/services/ebbtop-agent/bin/ebbtop-agent --port 45976\n"),
                sha256_hex(b"third party notices\n"),
            )
            .into_bytes(),
        );
        assert_eq!(
            stage_into(dir.path(), &pkg.bytes(), "0.5.9").err(),
            Some(Refusal::Archive("inner sums"))
        );

        // A SHA256SUMS that does not cover all four payload members.
        let pkg = Pkg::new("0.5.9").with(
            "SHA256SUMS",
            format!(
                "{}  BUILD\n{}  ebbtop-agent\n",
                sha256_hex(b"commit=7410726\nversion=0.5.9\n"),
                sha256_hex(b"\x7fELF fake agent binary")
            )
            .into_bytes(),
        );
        let updates = dir.path().join(UPDATES_DIR);
        assert_eq!(
            stage(&pkg.bytes(), dir.path(), &updates.join("s2"), "0.5.9").err(),
            Some(Refusal::Archive("inner sums"))
        );
    }

    #[test]
    fn build_version_must_equal_the_header() {
        let dir = tmp();
        // An internally consistent 0.5.8 package pushed as 0.5.9.
        let pkg = Pkg::new("0.5.8");
        assert_eq!(
            stage_into(dir.path(), &pkg.bytes(), "0.5.9").err(),
            Some(Refusal::Archive("BUILD version"))
        );
        // A BUILD with no version line at all (sums rebuilt so the refusal is
        // BUILD's, not the inner sums').
        let pkg = Pkg::new("0.5.9")
            .with("BUILD", b"commit=7410726\n".to_vec())
            .rebuild_sums();
        let updates = dir.path().join(UPDATES_DIR);
        assert_eq!(
            stage(&pkg.bytes(), dir.path(), &updates.join("s2"), "0.5.9").err(),
            Some(Refusal::Archive("BUILD version"))
        );
    }

    #[test]
    fn a_non_gzip_body_is_an_unreadable_archive() {
        let dir = tmp();
        let updates = dir.path().join(UPDATES_DIR);
        assert_eq!(
            stage(
                b"definitely not gzip",
                &updates,
                &updates.join("s"),
                "0.5.9"
            )
            .err(),
            Some(Refusal::Archive("unreadable archive"))
        );
    }

    #[test]
    fn a_corrupt_tar_header_is_an_unreadable_archive() {
        let dir = tmp();
        let mut tar = make_tar(&[("BUILD", b"version=0.5.9\n")]);
        tar[0] ^= 0xff; // break the first header's checksum
        let updates = dir.path().join(UPDATES_DIR);
        assert_eq!(
            stage(&gzip(&tar), dir.path(), &updates.join("s"), "0.5.9").err(),
            Some(Refusal::Archive("unreadable archive"))
        );
    }

    // ---------------------------------------------------------------- framing

    #[test]
    fn the_end_of_archive_record_is_required() {
        let dir = tmp();
        let mut tar = Pkg::new("0.5.9").tar();
        // Drop the two zero records: a stream that stops after the last
        // member is not a complete tar file.
        tar.truncate(tar.len() - 1024);
        let updates = dir.path().join(UPDATES_DIR);
        assert_eq!(
            stage(&gzip(&tar), dir.path(), &updates.join("s"), "0.5.9").err(),
            Some(Refusal::Archive("framing"))
        );

        // One zero record only.
        let mut tar = Pkg::new("0.5.9").tar();
        tar.truncate(tar.len() - 512);
        assert_eq!(
            stage(&gzip(&tar), dir.path(), &updates.join("s2"), "0.5.9").err(),
            Some(Refusal::Archive("framing"))
        );
    }

    #[test]
    fn the_published_zero_padding_is_accepted_and_trailing_bytes_are_not() {
        let dir = tmp();
        let updates = dir.path().join(UPDATES_DIR);

        // GNU tar pads the archive to a 10240-byte record: extra zero bytes
        // after the end-of-archive record are the published shape.
        let mut tar = Pkg::new("0.5.9").tar();
        let padded = tar.len().div_ceil(10240) * 10240;
        tar.extend(std::iter::repeat_n(0u8, padded - tar.len()));
        assert!(tar.len() > 1024);
        stage(&gzip(&tar), dir.path(), &updates.join("padded"), "0.5.9").unwrap();

        // Anything non-zero after the record is trailing garbage.
        let mut tar = Pkg::new("0.5.9").tar();
        tar.extend_from_slice(&header("smuggled", 6, 0o644, b'0'));
        tar.extend_from_slice(b"secret");
        assert_eq!(
            stage(&gzip(&tar), dir.path(), &updates.join("s"), "0.5.9").err(),
            Some(Refusal::Archive("framing"))
        );
    }

    /// A2: the zero padding after the end-of-archive record is capped, not
    /// merely zero. 64 KiB is framing; one byte more is a refusal. The real
    /// release's 10240-byte-record padding stays accepted.
    #[test]
    fn the_framing_padding_after_the_record_is_capped() {
        let dir = tmp();
        let updates = dir.path().join(UPDATES_DIR);

        // The published shape first: a few KiB of padding to a 10240 record.
        let mut tar = Pkg::new("0.5.9").tar();
        let padded = tar.len().div_ceil(10240) * 10240;
        let published_padding = padded - tar.len();
        tar.extend(std::iter::repeat_n(0u8, published_padding));
        assert!(published_padding <= MAX_FRAMING_PADDING as usize);
        stage(&gzip(&tar), dir.path(), &updates.join("pub"), "0.5.9").unwrap();

        // Exactly the cap is still framing.
        let mut tar = Pkg::new("0.5.9").tar();
        tar.extend(std::iter::repeat_n(0u8, MAX_FRAMING_PADDING as usize));
        stage(&gzip(&tar), dir.path(), &updates.join("cap"), "0.5.9").unwrap();

        // One zero byte past the cap is not.
        let mut tar = Pkg::new("0.5.9").tar();
        tar.extend(std::iter::repeat_n(0u8, MAX_FRAMING_PADDING as usize + 1));
        assert_eq!(
            stage(&gzip(&tar), dir.path(), &updates.join("over"), "0.5.9").err(),
            Some(Refusal::Archive("framing"))
        );
        assert!(
            !updates.join("over").exists(),
            "a refused archive leaves no staging tree"
        );

        // And a body-sized zero tail (the shape the cap exists for) is refused
        // by the cap, not by the 16 MiB body limit.
        let mut tar = Pkg::new("0.5.9").tar();
        tar.extend(std::iter::repeat_n(0u8, 4 * 1024 * 1024));
        assert_eq!(
            stage(&gzip(&tar), dir.path(), &updates.join("tail"), "0.5.9").err(),
            Some(Refusal::Archive("framing"))
        );
    }

    #[test]
    fn a_base_256_size_field_is_refused() {
        let dir = tmp();
        let updates = dir.path().join(UPDATES_DIR);
        let mut tar = Pkg::new("0.5.9").tar();
        // GNU's base-256 encoding: the high bit of the size field is set.
        tar[124] = 0x80;
        tar[125] = 0x00;
        // Keep the header checksum valid for the mutated header.
        let mut block = [0u8; 512];
        block.copy_from_slice(&tar[..512]);
        for slot in &mut block[148..156] {
            *slot = b' ';
        }
        let sum: u64 = block.iter().map(|x| *x as u64).sum();
        tar[148..156].copy_from_slice(format!("{sum:06o}\0 ").as_bytes());
        assert_eq!(
            stage(&gzip(&tar), dir.path(), &updates.join("s"), "0.5.9").err(),
            Some(Refusal::Archive("framing"))
        );
    }

    #[test]
    fn a_gzip_stream_that_does_not_end_cleanly_is_refused() {
        let dir = tmp();
        let updates = dir.path().join(UPDATES_DIR);

        // A truncated gzip stream (the CRC and length trailer are gone).
        let full = Pkg::new("0.5.9").bytes();
        let truncated = &full[..full.len() - 6];
        assert_eq!(
            stage(truncated, dir.path(), &updates.join("s"), "0.5.9").err(),
            Some(Refusal::Archive("framing"))
        );

        // A byte appended after the gzip stream: not a member, not padding.
        let mut with_tail = full.clone();
        with_tail.extend_from_slice(b"garbage after the member");
        assert_eq!(
            stage(&with_tail, dir.path(), &updates.join("s2"), "0.5.9").err(),
            Some(Refusal::Archive("framing"))
        );
    }

    #[test]
    fn a_refused_archive_leaves_no_staging_tree() {
        let dir = tmp();
        let pkg = Pkg::new("0.5.9").with("extra-note.txt", b"hello".to_vec());
        assert!(stage_into(dir.path(), &pkg.bytes(), "0.5.9").is_err());
        let updates = dir.path().join(UPDATES_DIR);
        // `updates/` may exist (it is created before the tree), but no staging
        // directory and no file may be left behind.
        let left: Vec<String> = std::fs::read_dir(&updates)
            .map(|rd| {
                rd.filter_map(|e| e.ok())
                    .map(|e| e.file_name().to_string_lossy().to_string())
                    .collect()
            })
            .unwrap_or_default();
        assert!(left.is_empty(), "{left:?}");
    }

    #[test]
    fn staging_directory_must_be_private_and_owned() {
        let dir = tmp();
        let pkg = Pkg::new("0.5.9").bytes();
        let updates = dir.path().join(UPDATES_DIR);
        std::fs::create_dir_all(&updates).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            // Group/other-writable `updates/`: fail closed rather than chmod
            // somebody else's directory into shape.
            std::fs::set_permissions(&updates, std::fs::Permissions::from_mode(0o777)).unwrap();
            assert_eq!(
                stage(&pkg, dir.path(), &updates.join("s"), "0.5.9").err(),
                Some(Refusal::Staging)
            );
            std::fs::set_permissions(&updates, std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        // A retry with the same version and digest replaces the earlier tree
        // rather than appending a second one: the directory is ours (0700) and
        // the admission lock means no live unit can be using it.
        std::fs::create_dir_all(updates.join("s")).unwrap();
        std::fs::write(updates.join("s").join("stale"), b"x").unwrap();
        let tree = stage(&pkg, dir.path(), &updates.join("s"), "0.5.9").unwrap();
        assert!(
            !updates.join("s").join("stale").exists(),
            "stale tree replaced"
        );
        assert!(updates.join("s").join("install-agent.sh").exists());
        drop(tree);
        // And an `updates/` path that is a file cannot be staged into.
        let blocked = tmp();
        std::fs::write(blocked.path().join(UPDATES_DIR), b"x").unwrap();
        assert_eq!(
            stage(
                &pkg,
                blocked.path(),
                &blocked.path().join(UPDATES_DIR).join("s"),
                "0.5.9"
            )
            .err(),
            Some(Refusal::Staging)
        );
    }

    #[test]
    fn a_dropped_staging_tree_is_removed_unless_the_unit_owns_it() {
        let dir = tmp();
        let pkg = Pkg::new("0.5.9");
        let updates = dir.path().join(UPDATES_DIR);
        let staging = updates.join("staging-0.5.9");

        let tree = stage(&pkg.bytes(), dir.path(), &staging, "0.5.9").unwrap();
        drop(tree);
        assert!(!staging.exists(), "a dropped request leaves no staged tree");

        let mut tree = stage(&pkg.bytes(), dir.path(), &staging, "0.5.9").unwrap();
        tree.disarm();
        drop(tree);
        assert!(staging.exists(), "the unit owns the tree after a start");
    }

    /// A2: custody runs over the whole chain, not the last two components. A
    /// world-writable ancestor refuses and leaves nothing behind; a clean
    /// chain (state directory, `updates/`, staging) accepts.
    #[test]
    fn custody_covers_every_ancestor_up_to_the_state_directory() {
        let root = tmp();
        let state = root.path().join("state");
        let staging = state.join(UPDATES_DIR).join("staging-0.5.9");
        let bytes = Pkg::new("0.5.9").bytes();
        std::fs::create_dir_all(&state).unwrap();

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let chmod = |p: &Path, mode: u32| {
                std::fs::set_permissions(p, std::fs::Permissions::from_mode(mode)).unwrap()
            };

            // The state directory is the top of the chain and is in it.
            chmod(&state, 0o777);
            assert_eq!(
                stage(&bytes, &state, &staging, "0.5.9").err(),
                Some(Refusal::Staging),
                "a world-writable state directory is not ours to stage through"
            );
            assert!(
                !staging.exists(),
                "the chain is refused before the staging path is touched"
            );

            // Group-writable is the same refusal.
            chmod(&state, 0o770);
            assert_eq!(
                stage(&bytes, &state, &staging, "0.5.9").err(),
                Some(Refusal::Staging)
            );

            // A clean chain accepts.
            chmod(&state, 0o700);
        }

        let tree = stage(&bytes, &state, &staging, "0.5.9").unwrap();
        assert!(staging.join("install-agent.sh").exists());
        drop(tree);
        assert!(!staging.exists());

        // A staging path outside the state directory is not this tree at all.
        let outside = root.path().join("elsewhere");
        std::fs::create_dir_all(&outside).unwrap();
        assert_eq!(
            stage(&bytes, &state, &outside.join("staging"), "0.5.9").err(),
            Some(Refusal::Staging)
        );
    }

    // ------------------------------------------------------------- admission

    const TEST_TOKEN: &str = "operator-token-for-admission-tests";

    /// `systemctl` and `systemd-run` fakes: a reachable, new-enough manager, an
    /// idle upgrade unit, and a `systemd-run` that accepts the job.
    fn admission_tools(dir: &Path) -> PathBuf {
        fake_tool(
            dir,
            "systemctl",
            "#!/bin/sh\ncase \"$*\" in\n  *--property=Version*) printf '259.9\\n'; exit 0 ;;\nesac\nprintf 'LoadState=not-found\\nActiveState=inactive\\n'\nexit 0\n",
        );
        fake_tool(dir, "systemd-run", "#!/bin/sh\nexit 0\n")
    }

    fn admission_state(dir: &Path, tools: PathBuf) -> crate::state::AppState {
        let mut state = crate::state::AppState::with_pairing_dir(dir);
        state.auth_token = Some(TEST_TOKEN.to_string());
        state.upgrade = cfg_for(dir, Some(tools));
        state
    }

    fn request_headers(sha: &str, version: &str) -> HeaderMap {
        use axum::http::HeaderName;
        let mut headers = HeaderMap::new();
        headers.insert(
            header::AUTHORIZATION,
            format!("Bearer {TEST_TOKEN}").parse().unwrap(),
        );
        for (name, value) in [(HEADER_VERSION, version), (HEADER_SHA256, sha)] {
            let name = HeaderName::from_bytes(name.as_bytes()).unwrap();
            headers.insert(name, value.parse().unwrap());
        }
        headers
    }

    fn staged_entries(dir: &Path) -> Vec<String> {
        std::fs::read_dir(dir.join(UPDATES_DIR))
            .map(|rd| {
                rd.filter_map(|e| e.ok())
                    .map(|e| e.file_name().to_string_lossy().to_string())
                    .collect()
            })
            .unwrap_or_default()
    }

    /// A3: cancelling while the body is still being read. Nothing has been
    /// created yet, so admission must simply be free again.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_request_cancelled_while_reading_the_body_leaves_no_tree_and_no_lock() {
        let dir = tmp();
        let state = admission_state(dir.path(), admission_tools(dir.path()));
        let bytes = Pkg::new("0.5.9").bytes();
        let sha = sha256_hex(&bytes);
        let headers = request_headers(&sha, "0.5.9");

        // A body that has started and never finishes: the request parks inside
        // `read_body`.
        let stream = futures_util::stream::iter(vec![Ok::<Bytes, std::io::Error>(
            Bytes::from_static(b"partial body"),
        )])
        .chain(futures_util::stream::pending());
        let mut request = Box::pin(run(&state, &headers, Body::from_stream(stream)));

        // Drive it until it holds admission and is waiting on the body.
        let mut waited = Duration::ZERO;
        loop {
            tokio::select! {
                _ = &mut request => panic!("the request finished instead of waiting for its body"),
                _ = tokio::time::sleep(Duration::from_millis(5)) => {}
            }
            if state.upgrade_lock.clone().try_lock_owned().is_err() {
                break;
            }
            assert!(
                waited < Duration::from_secs(10),
                "the request never took admission"
            );
            waited += Duration::from_millis(5);
        }

        // Cancel it mid-read.
        drop(request);
        assert!(
            state.upgrade_lock.clone().try_lock_owned().is_ok(),
            "a cancelled body read must not keep admission"
        );
        assert!(staged_entries(dir.path()).is_empty(), "nothing was staged");

        // The next independent request is admitted and stages normally.
        let reply = run(&state, &headers, Body::from(bytes)).await.unwrap();
        assert_eq!(staged_entries(dir.path()).len(), 1);
        drop(reply);
        assert!(staged_entries(dir.path()).is_empty());
    }

    /// A3: cancelling while the blocking stage is in flight. The guard travels
    /// with the blocking task, so admission stays held until the tree the task
    /// created has been removed; then a later request is admitted.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_request_cancelled_during_the_stage_holds_admission_until_the_tree_is_gone() {
        let dir = tmp();
        let state = admission_state(dir.path(), admission_tools(dir.path()));
        let bytes = Pkg::new("0.5.9").bytes();
        let sha = sha256_hex(&bytes);
        let headers = request_headers(&sha, "0.5.9");
        let staging = dir
            .path()
            .join(UPDATES_DIR)
            .join(format!("staging-0.5.9-{sha}"));
        let gate = stage_gate::arm(&staging);

        let mut request = Box::pin(run(&state, &headers, Body::from(bytes.clone())));
        tokio::select! {
            _ = &mut request => panic!("the request finished instead of staging"),
            _ = gate.entered() => {}
        }
        // The stage is genuinely in progress: the tree exists on disk.
        assert!(staging.exists(), "the stage really is in flight");
        drop(request);

        // The cancelled request still owns admission: the blocking stage holds
        // the lock, so a second request is refused, never queued.
        let second = tokio::time::timeout(
            Duration::from_secs(10),
            run(&state, &headers, Body::from(bytes.clone())),
        )
        .await
        .expect("a second request is answered, never queued");
        // Release the paused stage before asserting, so a failing assertion can
        // never leave the blocking pool parked.
        gate.release();
        assert_eq!(
            second.err(),
            Some(Refusal::Busy),
            "a cancelled stage must not release admission"
        );
        // Wait for the blocking stage to end. The tree is removed before the
        // lock is released, so a free lock means the tree is already gone.
        let mut waited = Duration::ZERO;
        while state.upgrade_lock.clone().try_lock_owned().is_err() {
            assert!(
                waited < Duration::from_secs(10),
                "admission was never released after the cancelled stage"
            );
            tokio::time::sleep(Duration::from_millis(5)).await;
            waited += Duration::from_millis(5);
        }
        assert!(
            !staging.exists(),
            "a cancelled stage leaves no staging tree"
        );

        // A later independent request is admitted, stages, and hands up.
        let reply = run(&state, &headers, Body::from(bytes)).await.unwrap();
        assert!(staging.exists(), "the later request is admitted");
        drop(reply);
        assert!(!staging.exists());
    }

    /// A3: cancelling between the stage and the start, i.e. dropping the
    /// accepted reply before its body is polled. The staged tree is removed
    /// and admission released.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_response_cancelled_between_the_stage_and_the_start_leaves_no_tree_and_no_lock() {
        let dir = tmp();
        let state = admission_state(dir.path(), admission_tools(dir.path()));
        let bytes = Pkg::new("0.5.9").bytes();
        let sha = sha256_hex(&bytes);
        let headers = request_headers(&sha, "0.5.9");
        let staging = dir
            .path()
            .join(UPDATES_DIR)
            .join(format!("staging-0.5.9-{sha}"));

        let reply = run(&state, &headers, Body::from(bytes)).await.unwrap();
        assert!(staging.exists(), "the accepted request staged its tree");
        assert!(
            state.upgrade_lock.clone().try_lock_owned().is_err(),
            "admission is carried by the reply until the unit owns the tree"
        );

        // Cancel between stage and start: the reply is dropped unpolled.
        drop(reply);
        assert!(
            !staging.exists(),
            "a cancelled response removes the staged tree"
        );
        assert!(
            state.upgrade_lock.clone().try_lock_owned().is_ok(),
            "and releases admission"
        );
    }

    // ------------------------------------------------------------------ body

    #[tokio::test]
    async fn read_body_keeps_the_bytes_it_hashed() {
        let body = vec![7u8; 4096];
        let buf = read_body(Body::from(body.clone())).await.unwrap();
        assert_eq!(buf, body);
        assert_eq!(sha256_hex(&buf), sha256_hex(&body));
    }

    #[tokio::test]
    async fn an_oversized_body_is_too_large() {
        let body = vec![0u8; MAX_ARCHIVE_BYTES + 1];
        assert_eq!(
            read_body(Body::from(body)).await.unwrap_err(),
            Refusal::TooLarge
        );
    }

    #[tokio::test]
    async fn a_body_that_breaks_below_the_cap_is_a_bad_body_not_too_large() {
        // The first chunk is fine and well under the cap; the second fails.
        let stream = futures_util::stream::iter(vec![
            Ok::<Bytes, std::io::Error>(Bytes::from_static(b"first chunk")),
            Err(std::io::Error::other("connection reset")),
        ]);
        let err = read_body(Body::from_stream(stream)).await.unwrap_err();
        assert_eq!(err, Refusal::BadBody);
        assert_eq!(err.status(), 400, "a broken upload is not 413");
    }

    // ------------------------------------------------------------ unit control

    #[test]
    fn start_unit_uses_the_one_proven_argv_and_no_timer() {
        let dir = tmp();
        let log = dir.path().join("argv.log");
        let body = format!(
            "#!/bin/sh\n{{ for a in \"$@\"; do printf '%s\\n' \"$a\"; done; printf '===\\n'; }} >> {}\nexit 0\n",
            log.display()
        );
        let tools = fake_tool(dir.path(), "systemd-run", &body);
        let cfg = cfg_for(dir.path(), Some(tools));
        let installer = dir.path().join("staging").join("install-agent.sh");
        start_unit(&cfg, &installer).unwrap();
        let calls = invocations(&log);
        assert_eq!(calls.len(), 1, "{calls:?}");
        assert_eq!(
            calls[0],
            vec![
                "--user".to_string(),
                format!("--unit={UNIT}"),
                "--collect".to_string(),
                installer.display().to_string(),
                "--update".to_string(),
                "--prebuilt".to_string(),
            ],
            "the argv is pinned: no timer, no shell"
        );
    }

    #[tokio::test]
    async fn the_unit_start_follows_the_json_chunk() {
        let dir = tmp();
        let log = dir.path().join("argv.log");
        let body = format!(
            "#!/bin/sh\n{{ for a in \"$@\"; do printf '%s\\n' \"$a\"; done; printf '===\\n'; }} >> {}\nexit 0\n",
            log.display()
        );
        let tools = fake_tool(dir.path(), "systemd-run", &body);
        let cfg = cfg_for(dir.path(), Some(tools));
        let pkg = Pkg::new("0.5.9");
        let updates = dir.path().join(UPDATES_DIR);
        let staging = updates.join("staging-0.5.9");
        let tree = stage(&pkg.bytes(), dir.path(), &staging, "0.5.9").unwrap();
        let lock = Arc::new(tokio::sync::Mutex::new(())).lock_owned().await;

        let mut stream = HandoffStream {
            chunk: Some(Bytes::from_static(b"{\"to_version\":\"0.5.9\"}")),
            start: Some(StartPlan {
                cfg,
                admitted: Admitted::new(tree, lock),
            }),
            pending: None,
        };

        // The JSON is the first item, and nothing has been started yet: the
        // transport has not taken it.
        let first = stream.next().await.unwrap().unwrap();
        assert_eq!(&first[..], b"{\"to_version\":\"0.5.9\"}");
        assert!(
            invocations(&log).is_empty(),
            "the unit must not start while the JSON is still in hand"
        );

        // The next poll is the handoff event: the unit starts, and the body
        // ends cleanly.
        assert!(stream.next().await.is_none());
        assert_eq!(invocations(&log).len(), 1, "exactly one unit after handoff");
        assert!(staging.exists(), "the unit owns the tree");

        // Dropping the response before the handoff leaves nothing behind.
        let pkg = Pkg::new("0.5.8");
        let staging2 = updates.join("staging-0.5.8");
        let tree = stage(&pkg.bytes(), dir.path(), &staging2, "0.5.8").unwrap();
        let lock = Arc::new(tokio::sync::Mutex::new(())).lock_owned().await;
        let stream = HandoffStream {
            chunk: Some(Bytes::from_static(b"{}")),
            start: Some(StartPlan {
                cfg: cfg_for(dir.path(), None),
                admitted: Admitted::new(tree, lock),
            }),
            pending: None,
        };
        drop(stream);
        assert!(!staging2.exists(), "a dropped response cleans up");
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
}
