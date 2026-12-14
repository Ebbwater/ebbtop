//! ebbtop P3a: pairing-code enrollment.
//!
//! `ebbtop-agent --pair` mints a six-digit code, writes it to
//! `<state>/pairing.json` (mode 600) and prints it once on stdout, along
//! with the state directory it wrote to, for the operator to type into the
//! client. The running agent answers
//! `POST /pair` with `{"code":"…"}`; a correct, unexpired, unused code is
//! consumed and exchanged for a client token written to
//! `<state>/clients.json` (mode 600).
//!
//! Properties this module enforces:
//! * six digits, 5 minute TTL, single use, minted on the agent host;
//! * never logged — no `println!`/journal line takes a code, and the HTTP
//!   handler never echoes one back in an error;
//! * never in a query string — the only transport is the POST body;
//! * a brute-force guard: five wrong attempts from one source address lock
//!   *that address* out for that code (the code itself stays valid for other
//!   addresses), so an attacker on the LAN gets 5 tries per minted code per
//!   address, not 10^6 — and cannot kill a pending enrollment for the legit
//!   user by guessing wrong.
//!
//! Issued tokens are read-only scoped (`read_only`): they authenticate the
//! same WebSocket gate as the operator's manual token but cannot reach the
//! `kill:` path. The manual token keeps every capability it has today.

use std::collections::HashMap;
use std::io::{self, Write};
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::secret;

/// Digits in a pairing code. Six is short enough to read off a terminal and
/// long enough with the 5-attempt guard (5 in 10^6 per code per source).
pub const CODE_DIGITS: usize = 6;
/// Code lifetime. The plan says "about 5 minutes".
pub const CODE_TTL_MS: u64 = 5 * 60 * 1000;
/// Wrong guesses allowed per source address against one minted code before
/// that source (only that source) is locked out for that code.
pub const MAX_ATTEMPTS: u32 = 5;
/// Newest client credentials kept; older ones are dropped on issue.
pub const MAX_CLIENTS: usize = 64;

/// Scope of an enrollment-issued token: read-only monitoring.
pub const SCOPE_READ_ONLY: &str = "read_only";
/// Scope of the operator's manual token (unchanged behaviour, `kill:` allowed).
pub const SCOPE_FULL: &str = "full";

/// `/pair` rate limits. The endpoint is unauthenticated by design (the code
/// is the credential), so a flood of guesses must be cheap to refuse and
/// must not stall the metrics path for real clients. Shape mirrors
/// `discovery::RateLimit`; the gaps are the strict pair-side values. Wrong
/// guesses themselves no longer write `pairing.json` (the per-source
/// attempt budget lives in memory — see [`PairAttemptTracker`]).
pub const PAIR_SOURCE_MIN_GAP: Duration = Duration::from_secs(1);
pub const PAIR_GLOBAL_MIN_GAP: Duration = Duration::from_millis(100);
pub const PAIR_MAX_TRACKED_SOURCES: usize = 1024;
pub const PAIR_TRACK_TTL: Duration = Duration::from_secs(60);

pub const PAIR_FILE: &str = "pairing.json";
pub const CLIENTS_FILE: &str = "clients.json";
/// Path of the enrollment endpoint on the agent's HTTP listener.
pub const PAIR_PATH: &str = "/pair";

/// Body of `POST /pair`. The code travels in the body, never the query
/// string, so it never lands in an access log or browser history. The decoder
/// mirror lives in `ebbtop_core::pairing::PairRequest`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PairRequest {
    pub code: String,
    #[serde(default)]
    pub label: Option<String>,
}

/// Successful `POST /pair` reply. The token is the only secret in it; the
/// decoder mirror is `ebbtop_core::pairing::PairResponse`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PairResponse {
    pub token: String,
    pub host: String,
    pub agent_version: String,
    #[serde(default)]
    pub nonce: Option<String>,
    #[serde(default)]
    pub scope: String,
}

pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Directory holding the agent's writable state (pairing code, issued
/// clients).
///
/// Resolution: `EBBTOP_STATE_DIR`, else the platform's default
/// ([`crate::platform::default_state_dir`]) — on macOS
/// `$HOME/Library/Application Support/ebbtop-agent` (where
/// `deploy/macos/install-agent.sh` installs and what its `--uninstall --purge`
/// deletes), on Windows `%LOCALAPPDATA%\ebbtop-agent` (the packaged
/// installer's purge target; `%USERPROFILE%\AppData\Local` when the variable
/// is unset), on Linux `$HOME/services/ebbtop-agent` (the directory
/// `deploy/install-agent.sh` already creates for `agent.env`) — else `.` when
/// neither the platform's home variable nor `LOCALAPPDATA` is set. The
/// service runs as the user, so `--pair` from an interactive shell and the
/// daemon agree without extra flags.
pub fn state_dir() -> PathBuf {
    if let Some(d) = std::env::var_os("EBBTOP_STATE_DIR")
        && !d.is_empty()
    {
        return PathBuf::from(d);
    }
    let platform = crate::platform::Platform::current();
    // Windows sessions set USERPROFILE, not HOME; a Git-Bash/MSYS shell sets
    // both, and there USERPROFILE is still the Windows profile the installer
    // uses. `LOCALAPPDATA` is read on Windows only, so a stray variable on a
    // unix host can never move unix state.
    let home = match platform {
        crate::platform::Platform::Windows => std::env::var_os("USERPROFILE")
            .or_else(|| std::env::var_os("HOME"))
            .filter(|h| !h.is_empty()),
        _ => std::env::var_os("HOME").filter(|h| !h.is_empty()),
    };
    let local_app_data = match platform {
        crate::platform::Platform::Windows => std::env::var_os("LOCALAPPDATA")
            .filter(|d| !d.is_empty())
            .map(PathBuf::from),
        _ => None,
    };
    match (home, local_app_data) {
        // Windows with a LOCALAPPDATA and no profile variable at all still
        // has the right directory; everywhere else a missing home is `.`.
        (None, Some(local)) => {
            crate::platform::default_state_dir(platform, Path::new(""), Some(local.as_path()))
        }
        (Some(h), local) => {
            crate::platform::default_state_dir(platform, Path::new(&h), local.as_deref())
        }
        (None, None) => PathBuf::from("."),
    }
}

/// The pending code file: what `--pair` writes and `/pair` consumes.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PendingCode {
    pub code: String,
    pub expires_at_ms: u64,
    /// Legacy global wrong-guess counter. Kept in the file (mint always
    /// writes 0) so older/newer agents read the same shape; the live budget
    /// is per-source and in-memory ([`PairAttemptTracker`]), never this.
    #[serde(default)]
    pub attempts: u32,
}

/// One issued client credential.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ClientRecord {
    pub token: String,
    #[serde(default)]
    pub label: Option<String>,
    pub issued_at_ms: u64,
    #[serde(default)]
    pub scope: String,
}

/// The whole credential store. A missing file is an empty store, so a host
/// that never paired is not an error.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ClientStore {
    #[serde(default)]
    pub version: u32,
    #[serde(default)]
    pub clients: Vec<ClientRecord>,
}

/// Why an exchange failed. `reason()` is the wire/HTTP message and contains
/// no code material and no timing side channel a caller could exploit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PairError {
    /// No code was minted (`--pair` not run) or it was already consumed.
    NoPendingCode,
    /// Code was wrong. A second attempt with the right code still works until
    /// this source reaches [`MAX_ATTEMPTS`] wrong guesses.
    WrongCode,
    /// Code existed but its TTL passed. It has been removed.
    Expired,
    /// This source exhausted its wrong-guess budget for the pending code and
    /// is locked out for it; the code itself remains valid for other sources
    /// until it expires, is consumed, or is replaced by a new mint.
    TooManyAttempts,
    /// The agent could not write its state directory.
    StateIo,
}

impl PairError {
    /// Stable, code-free explanation for the client.
    pub fn reason(self) -> &'static str {
        match self {
            PairError::NoPendingCode => "no pending pairing code",
            PairError::WrongCode => "invalid pairing code",
            PairError::Expired => "pairing code expired",
            PairError::TooManyAttempts => {
                "too many attempts from this address for this pairing code"
            }
            PairError::StateIo => "agent could not write its state directory",
        }
    }
}

impl std::fmt::Display for PairError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.reason())
    }
}

impl std::error::Error for PairError {}

/// File-backed pairing state rooted at one directory.
pub struct PairingStore {
    dir: PathBuf,
    /// Per-source wrong-guess budget for the pending code. In memory only:
    /// an agent restart inside the code's TTL resets budgets (the code file,
    /// its absolute expiry, and the global `/pair` rate limit bound the
    /// exposure — see [`PairAttemptTracker`]).
    attempt_tracker: Mutex<PairAttemptTracker>,
}

/// Journal line for the moment one source locks itself out of the pending
/// code. Pure so the format is testable like the kill lines; takes only the
/// source address and the attempt count — never a presented or expected
/// code, and never a token.
pub fn journal_pair_lockout_line(source: IpAddr, attempts: u32) -> String {
    format!("ebbtop pair lockout source={source} attempts={attempts}")
}

/// Per-source wrong-guess counts for `/pair`, keyed by `(source, code)` where
/// the code identity is its persisted `expires_at_ms` (minting a replacement
/// code mints a new identity, so a lockout never carries across a re-mint —
/// including a re-mint by the separate `--pair` process, whose store is a
/// different instance; identity comes from the file, not from `mint()`).
///
/// Entries live until their code expires (at most [`CODE_TTL_MS`], *not* the
/// 60 s rate-limit track TTL) and are pruned opportunistically on access;
/// the map is capped at [`PAIR_MAX_TRACKED_SOURCES`] entries with the same
/// prune-expired-then-drop-oldest-half rule as [`PairRateLimit`]. Locked
/// sources neither count nor extend: once at [`MAX_ATTEMPTS`], further tries
/// change nothing until the identity expires or is consumed.
#[derive(Debug, Default)]
struct PairAttemptTracker {
    per_source: HashMap<(IpAddr, u64), AttemptEntry>,
}

#[derive(Debug, Clone, Copy)]
struct AttemptEntry {
    wrong: u32,
    first_seen: Instant,
}

/// What recording one wrong guess did to a source's budget.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WrongOutcome {
    /// Counted, source still has tries left.
    Counted,
    /// This guess reached [`MAX_ATTEMPTS`]: the lockout transition (journal
    /// exactly this once, never for later locked tries).
    NewlyLocked,
    /// Source was already locked; nothing was counted or extended.
    AlreadyLocked,
}

impl PairAttemptTracker {
    #[cfg(test)]
    fn tracked(&self) -> usize {
        self.per_source.len()
    }

    /// Drop entries whose code identity has expired by `at_ms`.
    fn prune_expired(&mut self, at_ms: u64) {
        self.per_source.retain(|(_, id), _| *id > at_ms);
    }

    /// Drop the oldest half by first-seen time (cap backstop, mirroring
    /// [`PairRateLimit::prune`]).
    fn drop_oldest_half(&mut self) {
        let mut ages: Vec<((IpAddr, u64), Instant)> = self
            .per_source
            .iter()
            .map(|(k, v)| (*k, v.first_seen))
            .collect();
        ages.sort_by_key(|(_, at)| *at);
        for (key, _) in ages.into_iter().take(PAIR_MAX_TRACKED_SOURCES / 2) {
            self.per_source.remove(&key);
        }
    }

    /// Is this source locked out for this code identity? Checked before the
    /// code comparison, so even the correct code is refused once locked.
    fn is_locked(&mut self, source: IpAddr, code_id: u64, at_ms: u64) -> bool {
        self.prune_expired(at_ms);
        self.per_source
            .get(&(source, code_id))
            .is_some_and(|e| e.wrong >= MAX_ATTEMPTS)
    }

    /// Record one wrong guess from `source` against `code_id`.
    fn record_wrong(&mut self, source: IpAddr, code_id: u64, at_ms: u64) -> WrongOutcome {
        self.prune_expired(at_ms);
        let key = (source, code_id);
        if let Some(entry) = self.per_source.get_mut(&key) {
            if entry.wrong >= MAX_ATTEMPTS {
                return WrongOutcome::AlreadyLocked;
            }
            entry.wrong += 1;
            return if entry.wrong >= MAX_ATTEMPTS {
                WrongOutcome::NewlyLocked
            } else {
                WrongOutcome::Counted
            };
        }
        if self.per_source.len() >= PAIR_MAX_TRACKED_SOURCES {
            self.drop_oldest_half();
        }
        self.per_source.insert(
            key,
            AttemptEntry {
                wrong: 1,
                first_seen: Instant::now(),
            },
        );
        if 1 >= MAX_ATTEMPTS {
            WrongOutcome::NewlyLocked
        } else {
            WrongOutcome::Counted
        }
    }

    /// Drop every entry for one code identity (consumed or expired).
    fn clear_identity(&mut self, code_id: u64) {
        self.per_source.retain(|(_, id), _| *id != code_id);
    }
}

/// Scope of `presented` within one already-read store, or None when no record
/// matches. Every record is compared so lookup time does not reveal which one
/// matched. An empty store is an ordinary "no such token"; the caller decides
/// what an unreadable store means.
fn scope_in(store: &ClientStore, presented: &str) -> Option<String> {
    if presented.is_empty() {
        return None;
    }
    let mut found: Option<String> = None;
    for rec in &store.clients {
        if secret::constant_time_eq(&rec.token, presented) && found.is_none() {
            found = Some(if rec.scope.is_empty() {
                SCOPE_READ_ONLY.to_string()
            } else {
                rec.scope.clone()
            });
        }
    }
    found
}

/// The client store exists but could not be read or parsed.
///
/// Distinct from an absent store, which is an ordinary "no issued tokens": a
/// caller that must prove a token is not paired fails closed on this, while a
/// missing file is simply an empty store.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StoreUnreadable;

impl PairingStore {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self {
            dir: dir.into(),
            attempt_tracker: Mutex::new(PairAttemptTracker::default()),
        }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn pair_file(&self) -> PathBuf {
        self.dir.join(PAIR_FILE)
    }

    pub fn clients_file(&self) -> PathBuf {
        self.dir.join(CLIENTS_FILE)
    }

    /// Create the state directory (0700 on unix) if it is missing.
    fn ensure_dir(&self) -> io::Result<()> {
        if self.dir.is_dir() {
            return Ok(());
        }
        std::fs::create_dir_all(&self.dir)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&self.dir, std::fs::Permissions::from_mode(0o700));
        }
        Ok(())
    }

    /// Mint a code, persist it as the single pending enrollment, return it.
    /// Minting again replaces the pending code (the operator re-ran `--pair`).
    pub fn mint(&self) -> io::Result<PendingCode> {
        let pending = PendingCode {
            code: secret::code(CODE_DIGITS),
            expires_at_ms: now_ms() + CODE_TTL_MS,
            attempts: 0,
        };
        self.write_private(&self.pair_file(), &serde_json::to_vec(&pending)?)?;
        Ok(pending)
    }

    /// The pending code, if one is readable and parseable. A corrupt file
    /// reads as "none" rather than panicking the request handler.
    pub fn read_pending(&self) -> Option<PendingCode> {
        let bytes = std::fs::read(self.pair_file()).ok()?;
        serde_json::from_slice(&bytes).ok()
    }

    /// Remove the pending code. Missing is success (single-use replay).
    pub fn clear_pending(&self) -> io::Result<()> {
        match std::fs::remove_file(self.pair_file()) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e),
        }
    }

    /// Exchange a presented code for one issued client token.
    ///
    /// `source` is the peer address of the `/pair` request. Wrong guesses
    /// count against that source only ([`PairAttemptTracker`]): after
    /// [`MAX_ATTEMPTS`] of them the source is locked out for this code —
    /// checked *before* the comparison, so even the right code is refused
    /// from a locked source — while the pending code itself survives for
    /// every other source. Wrong guesses write nothing to disk.
    ///
    /// Order matters: the pending code is deleted *before* the token is
    /// written, so a crash mid-exchange costs a re-pair instead of leaking a
    /// second token for one code. The tracker lock is never held across
    /// file I/O.
    pub fn exchange(
        &self,
        source: IpAddr,
        presented: &str,
        label: Option<&str>,
        at_ms: u64,
    ) -> Result<ClientRecord, PairError> {
        let Some(pending) = self.read_pending() else {
            return Err(PairError::NoPendingCode);
        };
        let now = at_ms;
        let code_id = pending.expires_at_ms;
        if now >= pending.expires_at_ms {
            let _ = self.clear_pending();
            self.attempt_tracker
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clear_identity(code_id);
            return Err(PairError::Expired);
        }
        {
            let mut tracker = self
                .attempt_tracker
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if tracker.is_locked(source, code_id, now) {
                return Err(PairError::TooManyAttempts);
            }
        }
        if !secret::constant_time_eq(&pending.code, presented.trim()) {
            let outcome = {
                let mut tracker = self
                    .attempt_tracker
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                tracker.record_wrong(source, code_id, now)
            };
            match outcome {
                WrongOutcome::Counted => Err(PairError::WrongCode),
                WrongOutcome::NewlyLocked => {
                    // Transition only: exactly one journal line per source
                    // per code, carrying the source and count, never a code.
                    crate::kill::journal_line(&journal_pair_lockout_line(source, MAX_ATTEMPTS));
                    Err(PairError::TooManyAttempts)
                }
                WrongOutcome::AlreadyLocked => Err(PairError::TooManyAttempts),
            }
        } else {
            self.clear_pending().map_err(|_| PairError::StateIo)?;
            self.attempt_tracker
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clear_identity(code_id);
            self.issue(label).map_err(|_| PairError::StateIo)
        }
    }

    /// Issue (append) a read-only client credential.
    pub fn issue(&self, label: Option<&str>) -> io::Result<ClientRecord> {
        let rec = ClientRecord {
            token: secret::token(),
            label: label
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty()),
            issued_at_ms: now_ms(),
            scope: SCOPE_READ_ONLY.to_string(),
        };
        let mut store = self.read_clients();
        store.clients.push(rec.clone());
        if store.clients.len() > MAX_CLIENTS {
            let drop = store.clients.len() - MAX_CLIENTS;
            store.clients.drain(0..drop);
        }
        store.version = 1;
        self.write_private(&self.clients_file(), &serde_json::to_vec(&store)?)?;
        Ok(rec)
    }

    /// The credential store. Missing or unparseable reads as empty.
    pub fn read_clients(&self) -> ClientStore {
        std::fs::read(self.clients_file())
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }

    /// True when the store file exists but cannot be read or parsed.
    ///
    /// A missing file is a host with no issued tokens, which is legitimately
    /// empty. An unreadable one is not: a caller that has to prove a token is
    /// NOT paired cannot do so, and must fail closed instead of reading the
    /// store as empty. `authenticate_checked` answers the same question from a
    /// single read; this remains for callers that only need the state.
    pub fn clients_unreadable(&self) -> bool {
        matches!(self.authenticate_checked(""), Err(StoreUnreadable))
    }

    /// Scope of an issued token, or None when it is not in the store.
    ///
    /// Every record is compared (no early return) so lookup time does not
    /// reveal which position matched.
    pub fn authenticate(&self, presented: &str) -> Option<String> {
        scope_in(&self.read_clients(), presented)
    }

    /// The same lookup from ONE read, distinguishing an unreadable store.
    ///
    /// `authenticate` reads a store it cannot parse as empty, which is right
    /// for the WebSocket gate but wrong for a caller that has to prove a token
    /// is *not* paired. `Err(StoreUnreadable)` means the store exists and
    /// cannot be read or parsed; `Ok(None)` means no such token, including an
    /// absent store. Reading twice would leave a window where the second read
    /// fails and the caller silently falls back to empty, so this is one read.
    pub fn authenticate_checked(&self, presented: &str) -> Result<Option<String>, StoreUnreadable> {
        let bytes = match std::fs::read(self.clients_file()) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(_) => return Err(StoreUnreadable),
            Ok(b) => b,
        };
        let store: ClientStore = serde_json::from_slice(&bytes).map_err(|_| StoreUnreadable)?;
        Ok(scope_in(&store, presented))
    }

    /// Write `bytes` to `path` atomically with mode 600: a temp file in the
    /// same directory, fsync, then rename over the target.
    fn write_private(&self, path: &Path, bytes: &[u8]) -> io::Result<()> {
        self.ensure_dir()?;
        let tmp = path.with_extension("tmp");
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut f = opts.open(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
        drop(f);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600))?;
        }
        std::fs::rename(&tmp, path)
    }
}

/// Per-source and global token bucket for `POST /pair`. One exchange per
/// [`PAIR_SOURCE_MIN_GAP`] per source address and one per
/// [`PAIR_GLOBAL_MIN_GAP`] overall, tracking at most
/// [`PAIR_MAX_TRACKED_SOURCES`] sources with the same prune-then-drop-oldest
/// rule as the discovery responder, so a spoofed-source flood cannot lock
/// real clients out forever. Pure and `Instant`-parameterised so it is
/// testable without a clock.
pub struct PairRateLimit {
    per_source: HashMap<IpAddr, Instant>,
    last_global: Option<Instant>,
    source_gap: Duration,
    global_gap: Duration,
}

impl Default for PairRateLimit {
    fn default() -> Self {
        Self::new()
    }
}

impl PairRateLimit {
    /// The shipped gaps ([`PAIR_SOURCE_MIN_GAP`], [`PAIR_GLOBAL_MIN_GAP`]).
    pub fn new() -> Self {
        Self::with_gaps(PAIR_SOURCE_MIN_GAP, PAIR_GLOBAL_MIN_GAP)
    }

    /// Explicit gaps: the test harness serves the production router with
    /// zero gaps so back-to-back posts in one test do not trip the limiter;
    /// the shipped gaps are pinned by [`Self::new`] and the HTTP test.
    pub fn with_gaps(source_gap: Duration, global_gap: Duration) -> Self {
        Self {
            per_source: HashMap::new(),
            last_global: None,
            source_gap,
            global_gap,
        }
    }

    /// May this source send an exchange at `now`? Records the request when
    /// true, so the caller commits by calling, not by calling twice.
    pub fn allow(&mut self, source: IpAddr, now: Instant) -> bool {
        if let Some(last) = self.last_global
            && now.saturating_duration_since(last) < self.global_gap
        {
            return false;
        }
        if let Some(last) = self.per_source.get(&source)
            && now.saturating_duration_since(*last) < self.source_gap
        {
            return false;
        }
        if self.per_source.len() >= PAIR_MAX_TRACKED_SOURCES {
            self.prune(now);
        }
        self.per_source.insert(source, now);
        self.last_global = Some(now);
        true
    }

    /// Drop expired entries; if the map is still full, drop the oldest half.
    fn prune(&mut self, now: Instant) {
        self.per_source
            .retain(|_, at| now.saturating_duration_since(*at) < PAIR_TRACK_TTL);
        if self.per_source.len() >= PAIR_MAX_TRACKED_SOURCES {
            let mut ages: Vec<(IpAddr, Instant)> =
                self.per_source.iter().map(|(k, v)| (*k, *v)).collect();
            ages.sort_by_key(|(_, at)| *at);
            for (ip, _) in ages.into_iter().take(PAIR_MAX_TRACKED_SOURCES / 2) {
                self.per_source.remove(&ip);
            }
        }
    }

    /// How many sources are currently tracked (test/observability).
    pub fn tracked(&self) -> usize {
        self.per_source.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    /// The upgrade decision has to tell "no issued tokens" from "a store we
    /// cannot read", and it must get both from ONE read: a second read that
    /// fails would silently fall back to empty.
    #[test]
    fn authenticate_checked_separates_an_absent_store_from_an_unreadable_one() {
        let (_dir, store) = store();
        // Absent: an ordinary "no such token", not an error.
        assert_eq!(store.authenticate_checked("tok"), Ok(None));
        // Unreadable: an error the caller must fail closed on.
        std::fs::write(store.clients_file(), b"{not json").unwrap();
        assert_eq!(store.authenticate_checked("tok"), Err(StoreUnreadable));
    }

    fn store() -> (tempfile::TempDir, PairingStore) {
        let dir = tempfile::tempdir().unwrap();
        let store = PairingStore::new(dir.path());
        (dir, store)
    }

    const ATTACKER: IpAddr = IpAddr::V4(std::net::Ipv4Addr::new(10, 0, 0, 9));
    const VICTIM: IpAddr = IpAddr::V4(std::net::Ipv4Addr::new(10, 0, 0, 7));

    fn wrong_code_for(code: &str) -> &'static str {
        if code == "000000" { "111111" } else { "000000" }
    }

    fn tracked_attempts(store: &PairingStore) -> usize {
        store
            .attempt_tracker
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .tracked()
    }

    #[test]
    fn pair_rate_limit_is_per_source_and_global() {
        use std::net::IpAddr;
        let ip = |s: &str| s.parse::<IpAddr>().unwrap();
        let t0 = Instant::now();
        let mut l = PairRateLimit::new();
        assert!(l.allow(ip("10.0.0.5"), t0));
        // same source inside the gap, and a different source inside the
        // global gap, are both refused
        assert!(!l.allow(
            ip("10.0.0.5"),
            t0 + PAIR_SOURCE_MIN_GAP - Duration::from_millis(1)
        ));
        assert!(!l.allow(ip("10.0.0.6"), t0 + Duration::from_millis(1)));
        // after the global gap a different source passes
        assert!(l.allow(ip("10.0.0.6"), t0 + PAIR_GLOBAL_MIN_GAP));
        // the first source passes again after its own gap
        assert!(l.allow(
            ip("10.0.0.5"),
            t0 + PAIR_SOURCE_MIN_GAP + PAIR_GLOBAL_MIN_GAP
        ));
    }

    #[test]
    fn pair_rate_limit_never_grows_past_the_cap() {
        use std::net::IpAddr;
        let t0 = Instant::now();
        let mut l = PairRateLimit::new();
        // one allowed request per source: the global gap forces spacing
        for n in 0..(PAIR_MAX_TRACKED_SOURCES + 64) as u32 {
            let at = t0 + PAIR_GLOBAL_MIN_GAP * (n + 1);
            let src: IpAddr = format!("10.{}.{}.{}", (n >> 16) & 0xff, (n >> 8) & 0xff, n & 0xff)
                .parse()
                .unwrap();
            let _ = l.allow(src, at);
        }
        assert!(
            l.tracked() <= PAIR_MAX_TRACKED_SOURCES,
            "tracked sources must stay capped: {}",
            l.tracked()
        );
    }

    #[test]
    fn mint_writes_a_pending_code_in_a_private_file() {
        let (dir, store) = store();
        let pending = store.mint().unwrap();
        assert_eq!(pending.code.len(), CODE_DIGITS);
        assert!(pending.code.bytes().all(|b| b.is_ascii_digit()));
        assert!(pending.expires_at_ms > now_ms());
        let on_disk = store.read_pending().unwrap();
        assert_eq!(on_disk, pending);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(dir.path().join(PAIR_FILE))
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o600, "pairing.json must not be group/world readable");
        }
    }

    #[test]
    fn exchange_with_the_right_code_issues_a_read_only_token_once() {
        let (_dir, store) = store();
        let pending = store.mint().unwrap();
        let rec = store
            .exchange(VICTIM, &pending.code, Some("laptop"), now_ms())
            .unwrap();
        assert_eq!(rec.scope, SCOPE_READ_ONLY);
        assert_eq!(rec.label.as_deref(), Some("laptop"));
        assert_eq!(rec.token.len(), 64);
        // stored and authenticatable, with its scope
        assert_eq!(
            store.authenticate(&rec.token).as_deref(),
            Some(SCOPE_READ_ONLY)
        );
        // single use: the code file is gone and a replay is refused
        assert!(store.read_pending().is_none());
        assert_eq!(
            store
                .exchange(VICTIM, &pending.code, None, now_ms())
                .unwrap_err(),
            PairError::NoPendingCode
        );
    }

    #[test]
    fn wrong_code_is_refused_and_the_code_still_works_afterwards() {
        let (_dir, store) = store();
        let pending = store.mint().unwrap();
        let on_disk_before = std::fs::read(store.pair_file()).unwrap();
        assert_eq!(
            store
                .exchange(VICTIM, wrong_code_for(&pending.code), None, now_ms())
                .unwrap_err(),
            PairError::WrongCode
        );
        // a wrong guess writes nothing: the persisted record (legacy global
        // `attempts` field included) is byte-identical afterwards
        assert_eq!(std::fs::read(store.pair_file()).unwrap(), on_disk_before);
        assert_eq!(store.read_pending().unwrap().attempts, 0);
        // a typo does not burn the enrollment
        let rec = store
            .exchange(VICTIM, &pending.code, None, now_ms())
            .unwrap();
        assert!(store.authenticate(&rec.token).is_some());
    }

    #[test]
    fn five_wrong_guesses_lock_only_the_attacker_source() {
        let (_dir, store) = store();
        let pending = store.mint().unwrap();
        let wrong = wrong_code_for(&pending.code);
        for n in 1..MAX_ATTEMPTS {
            assert_eq!(
                store.exchange(ATTACKER, wrong, None, now_ms()).unwrap_err(),
                PairError::WrongCode,
                "attempt {n}"
            );
        }
        // the fifth wrong guess locks the attacker source out…
        assert_eq!(
            store.exchange(ATTACKER, wrong, None, now_ms()).unwrap_err(),
            PairError::TooManyAttempts
        );
        // …but the pending code itself survives
        assert!(
            store.read_pending().is_some(),
            "attacker guesses must not delete the pending code"
        );
        // locked is locked: even the right code is refused from this source,
        // and further tries neither count nor revive anything
        assert_eq!(
            store
                .exchange(ATTACKER, &pending.code, None, now_ms())
                .unwrap_err(),
            PairError::TooManyAttempts
        );
        assert_eq!(
            store.exchange(ATTACKER, wrong, None, now_ms()).unwrap_err(),
            PairError::TooManyAttempts
        );
        assert!(store.read_pending().is_some());
    }

    #[test]
    fn victim_source_still_succeeds_after_attacker_lockout() {
        let (_dir, store) = store();
        let pending = store.mint().unwrap();
        let wrong = wrong_code_for(&pending.code);
        for _ in 0..MAX_ATTEMPTS {
            let _ = store.exchange(ATTACKER, wrong, None, now_ms());
        }
        // a different source is untouched by the attacker's lockout
        let rec = store
            .exchange(VICTIM, &pending.code, None, now_ms())
            .unwrap();
        assert_eq!(rec.scope, SCOPE_READ_ONLY);
        assert!(store.authenticate(&rec.token).is_some());
        // consumed exactly once, for everyone
        assert!(store.read_pending().is_none());
        assert_eq!(
            store
                .exchange(ATTACKER, &pending.code, None, now_ms())
                .unwrap_err(),
            PairError::NoPendingCode
        );
    }

    #[test]
    fn attempt_budgets_are_independent_per_source() {
        let (_dir, store) = store();
        let pending = store.mint().unwrap();
        let wrong = wrong_code_for(&pending.code);
        // attacker spends two, victim spends four — neither sees the other's count
        for _ in 0..2 {
            assert_eq!(
                store.exchange(ATTACKER, wrong, None, now_ms()).unwrap_err(),
                PairError::WrongCode
            );
        }
        for _ in 0..(MAX_ATTEMPTS - 1) {
            assert_eq!(
                store.exchange(VICTIM, wrong, None, now_ms()).unwrap_err(),
                PairError::WrongCode
            );
        }
        // victim's fifth try is the right code and still works
        let rec = store
            .exchange(VICTIM, &pending.code, None, now_ms())
            .unwrap();
        assert!(store.authenticate(&rec.token).is_some());
    }

    #[test]
    fn lockout_is_scoped_to_the_pending_code() {
        let (_dir, store) = store();
        let pending = store.mint().unwrap();
        let wrong = wrong_code_for(&pending.code);
        for _ in 0..MAX_ATTEMPTS {
            let _ = store.exchange(ATTACKER, wrong, None, now_ms());
        }
        assert_eq!(
            store
                .exchange(ATTACKER, &pending.code, None, now_ms())
                .unwrap_err(),
            PairError::TooManyAttempts
        );
        // a re-mint replaces the pending code (new identity): the lockout
        // does not carry across, and the old code is simply wrong now
        let replacement = PendingCode {
            code: "654321".into(),
            expires_at_ms: pending.expires_at_ms + 1_000,
            attempts: 0,
        };
        store
            .write_private(
                &store.pair_file(),
                &serde_json::to_vec(&replacement).unwrap(),
            )
            .unwrap();
        assert_eq!(
            store
                .exchange(VICTIM, &pending.code, None, now_ms())
                .unwrap_err(),
            PairError::WrongCode
        );
        assert_eq!(
            store
                .exchange(ATTACKER, wrong_code_for(&replacement.code), None, now_ms())
                .unwrap_err(),
            PairError::WrongCode,
            "fresh code, fresh budget"
        );
        let rec = store
            .exchange(ATTACKER, &replacement.code, None, now_ms())
            .unwrap();
        assert!(store.authenticate(&rec.token).is_some());
    }

    #[test]
    fn an_expired_code_prunes_its_attempt_entries() {
        let (_dir, store) = store();
        let pending = store.mint().unwrap();
        let _ = store.exchange(ATTACKER, wrong_code_for(&pending.code), None, now_ms());
        assert_eq!(tracked_attempts(&store), 1);
        assert_eq!(
            store
                .exchange(ATTACKER, &pending.code, None, pending.expires_at_ms)
                .unwrap_err(),
            PairError::Expired
        );
        assert_eq!(tracked_attempts(&store), 0, "expired identity pruned");
    }

    #[test]
    fn attempt_tracker_never_grows_past_the_cap() {
        let (_dir, store) = store();
        let pending = store.mint().unwrap();
        let wrong = wrong_code_for(&pending.code);
        for n in 0..(PAIR_MAX_TRACKED_SOURCES + 64) as u32 {
            let src: IpAddr = format!("10.{}.{}.{}", (n >> 16) & 0xff, (n >> 8) & 0xff, n & 0xff)
                .parse()
                .unwrap();
            let _ = store.exchange(src, wrong, None, now_ms());
        }
        assert!(
            tracked_attempts(&store) <= PAIR_MAX_TRACKED_SOURCES,
            "tracked attempts must stay capped: {}",
            tracked_attempts(&store)
        );
    }

    #[test]
    fn restart_resets_attempt_budgets_but_not_the_code() {
        let (dir, store) = store();
        let pending = store.mint().unwrap();
        let wrong = wrong_code_for(&pending.code);
        for _ in 0..MAX_ATTEMPTS {
            let _ = store.exchange(ATTACKER, wrong, None, now_ms());
        }
        assert_eq!(
            store
                .exchange(ATTACKER, &pending.code, None, now_ms())
                .unwrap_err(),
            PairError::TooManyAttempts
        );
        // an agent restart is a fresh store on the same directory: budgets
        // reset, but the persisted code and its absolute expiry do not move
        drop(store);
        let restarted = PairingStore::new(dir.path());
        let on_disk = restarted.read_pending().unwrap();
        assert_eq!(on_disk.code, pending.code);
        assert_eq!(on_disk.expires_at_ms, pending.expires_at_ms);
        assert_eq!(
            restarted
                .exchange(ATTACKER, wrong, None, now_ms())
                .unwrap_err(),
            PairError::WrongCode,
            "fresh budget after restart"
        );
        let rec = restarted
            .exchange(ATTACKER, &pending.code, None, now_ms())
            .unwrap();
        assert!(restarted.authenticate(&rec.token).is_some());
    }

    #[test]
    fn lockout_journals_once_on_the_transition_and_never_carries_code_material() {
        // a unique source so parallel tests' lockout lines cannot pollute the count
        const SOURCE: IpAddr = IpAddr::V4(std::net::Ipv4Addr::new(10, 99, 99, 99));
        let (_dir, store) = store();
        let pending = store.mint().unwrap();
        let wrong = wrong_code_for(&pending.code);
        for _ in 0..MAX_ATTEMPTS {
            let _ = store.exchange(SOURCE, wrong, None, now_ms());
        }
        // locked tries afterwards journal nothing further
        for _ in 0..2 {
            let _ = store.exchange(SOURCE, wrong, None, now_ms());
        }
        // the capture sink is process-global and tests run in parallel:
        // peek (never drain — that would steal a parallel test's lines) and
        // count only this test's exact line (unique source above)
        let expected = format!("ebbtop pair lockout source={SOURCE} attempts={MAX_ATTEMPTS}");
        let lines: Vec<String> = crate::kill::test_journal::peek()
            .into_iter()
            .filter(|l| l == &expected)
            .collect();
        assert_eq!(lines.len(), 1, "exactly one transition line: {lines:?}");
        assert_eq!(lines[0], expected);
        assert_eq!(
            journal_pair_lockout_line(SOURCE, MAX_ATTEMPTS),
            "ebbtop pair lockout source=10.99.99.99 attempts=5"
        );
        assert!(!lines[0].contains(&pending.code), "code in journal line");
        assert!(!lines[0].contains(wrong), "presented code in journal line");
    }

    #[test]
    fn an_expired_code_is_refused_and_removed() {
        let (_dir, store) = store();
        let pending = PendingCode {
            code: "424242".into(),
            expires_at_ms: now_ms() - 1,
            attempts: 0,
        };
        store
            .write_private(&store.pair_file(), &serde_json::to_vec(&pending).unwrap())
            .unwrap();
        assert_eq!(
            store
                .exchange(VICTIM, "424242", None, now_ms())
                .unwrap_err(),
            PairError::Expired
        );
        assert!(store.read_pending().is_none());
        assert!(
            !store.clients_file().exists(),
            "no token from an expired code"
        );
    }

    #[test]
    fn no_minted_code_means_no_enrollment() {
        let (_dir, store) = store();
        assert_eq!(
            store
                .exchange(VICTIM, "123456", None, now_ms())
                .unwrap_err(),
            PairError::NoPendingCode
        );
    }

    #[test]
    fn authenticate_rejects_unknown_and_empty_tokens() {
        let (_dir, store) = store();
        let rec = store.issue(None).unwrap();
        assert!(store.authenticate(&rec.token).is_some());
        assert!(store.authenticate("").is_none());
        assert!(store.authenticate(&"f".repeat(64)).is_none());
        // a prefix is not a token
        assert!(store.authenticate(&rec.token[..63]).is_none());
    }

    #[test]
    fn issued_tokens_are_distinct() {
        let (_dir, store) = store();
        let a = store.issue(None).unwrap();
        let b = store.issue(None).unwrap();
        assert_ne!(a.token, b.token);
        assert_eq!(store.read_clients().clients.len(), 2);
    }

    #[test]
    fn the_store_is_capped_and_drops_the_oldest() {
        let (_dir, store) = store();
        let mut first = String::new();
        for i in 0..MAX_CLIENTS + 2 {
            let rec = store.issue(Some(&format!("c{i}"))).unwrap();
            if i == 0 {
                first = rec.token;
            }
        }
        let clients = store.read_clients().clients;
        assert_eq!(clients.len(), MAX_CLIENTS);
        assert!(
            store.authenticate(&first).is_none(),
            "oldest must be evicted"
        );
    }

    #[test]
    fn a_state_dir_that_cannot_be_created_reports_state_io() {
        let dir = tempfile::tempdir().unwrap();
        let blocker = dir.path().join("file-not-dir");
        std::fs::File::create(&blocker)
            .unwrap()
            .write_all(b"x")
            .unwrap();
        let store = PairingStore::new(blocker.join("sub"));
        // write_private fails because a file sits where the dir belongs
        assert!(store.mint().is_err());
    }

    #[test]
    fn state_dir_prefers_the_env_override() {
        // Not a process-global env test: just assert the documented default
        // shape so a rename of the directory is a deliberate change. The
        // per-platform rows must agree with the installer that creates (and
        // purges) the directory: see `platform::default_state_dir`.
        if std::env::var_os("EBBTOP_STATE_DIR").is_some() {
            return;
        }
        match crate::platform::Platform::current() {
            crate::platform::Platform::MacOs => {
                if let Some(h) = std::env::var_os("HOME").map(PathBuf::from) {
                    assert!(state_dir().starts_with(&h));
                    assert!(state_dir().ends_with("Library/Application Support/ebbtop-agent"));
                }
            }
            crate::platform::Platform::Windows => {
                // `%LOCALAPPDATA%\ebbtop-agent` when the session sets it,
                // else the documented default `<profile>\AppData\Local\…`.
                let dir = state_dir();
                assert!(dir.ends_with("ebbtop-agent"), "{dir:?}");
                if let Some(local) = std::env::var_os("LOCALAPPDATA").filter(|d| !d.is_empty()) {
                    assert_eq!(dir, PathBuf::from(local).join("ebbtop-agent"));
                } else if let Some(profile) = std::env::var_os("USERPROFILE") {
                    assert_eq!(
                        dir,
                        PathBuf::from(profile)
                            .join("AppData")
                            .join("Local")
                            .join("ebbtop-agent")
                    );
                }
            }
            crate::platform::Platform::Linux => {
                if let Some(h) = std::env::var_os("HOME").map(PathBuf::from) {
                    assert!(state_dir().starts_with(&h));
                    assert!(state_dir().ends_with("services/ebbtop-agent"));
                }
            }
        }
    }

    /// The exact bytes `/pair` returns, pinned here AND in
    /// `ebbtop_core::pairing::tests::PAIR_RESPONSE_FIXTURE`.
    const PAIR_RESPONSE_FIXTURE: &str = r#"{"token":"placeholder-not-a-credential","host":"host-lab","agent_version":"0.2.8","nonce":"00112233445566778899aabbccddeeff","scope":"read_only"}"#;

    #[test]
    fn pair_response_bytes_are_pinned() {
        let r = PairResponse {
            token: "placeholder-not-a-credential".into(),
            host: "host-lab".into(),
            agent_version: "0.2.8".into(),
            nonce: Some("00112233445566778899aabbccddeeff".into()),
            scope: SCOPE_READ_ONLY.into(),
        };
        assert_eq!(serde_json::to_string(&r).unwrap(), PAIR_RESPONSE_FIXTURE);
        // the request type accepts body-only codes (never a query string)
        let q: PairRequest = serde_json::from_str(r#"{"code":"123456"}"#).unwrap();
        assert_eq!(q.code, "123456");
        assert!(q.label.is_none());
    }

    /// A code must never be recoverable from the credential store or the
    /// error text: only the token is persisted.
    #[test]
    fn issued_store_holds_no_code_material() {
        let (_dir, store) = store();
        let pending = store.mint().unwrap();
        store
            .exchange(VICTIM, &pending.code, None, now_ms())
            .unwrap();
        let raw = std::fs::read_to_string(store.clients_file()).unwrap();
        assert!(!raw.contains(&pending.code));
        for e in [
            PairError::NoPendingCode,
            PairError::WrongCode,
            PairError::Expired,
            PairError::TooManyAttempts,
            PairError::StateIo,
        ] {
            assert!(!e.reason().contains(&pending.code));
        }
    }
}
