//! Shared agent state: sysinfo handles and hot JSON cache.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize};
use std::time::{Duration, Instant};
use sysinfo::{Components, Disks, Networks, System};
use tokio::sync::Mutex;

use crate::secret;

pub type SharedSystem = Arc<Mutex<System>>;
pub type SharedComponents = Arc<Mutex<Components>>;
pub type SharedDisks = Arc<Mutex<Disks>>;
pub type SharedNetworks = Arc<Mutex<Networks>>;

#[cfg(target_os = "linux")]
#[derive(Default)]
pub struct ProcCpuTracker {
    pub last_total: u64,
    pub last_per_pid: HashMap<u32, u64>,
    /// PID → process name cache. Mirrors the non-Linux `ProcessCache.names`.
    /// On a Pi with ~150-300 mostly-stable processes this avoids re-allocating
    /// the same `String`s on every processes poll (~once per 1.5s).
    pub names: HashMap<u32, String>,
    /// PID → cgroup path. Read once per pid and reused: /proc/<pid>/cgroup is
    /// an extra open per process per poll, and the path only changes for a pid
    /// that is moved between cgroups, which is rare enough to accept a stale
    /// value until the pid exits. Pruned with `names`.
    pub cgroups: HashMap<u32, String>,
}

#[cfg(not(target_os = "linux"))]
pub struct ProcessCache {
    pub names: HashMap<u32, String>,
    pub reusable_vec: Vec<crate::types::ProcessInfo>,
}

#[cfg(not(target_os = "linux"))]
impl Default for ProcessCache {
    fn default() -> Self {
        Self {
            names: HashMap::with_capacity(1000), // Pre-allocate for typical modern system process count
            reusable_vec: Vec::with_capacity(1000),
        }
    }
}

#[derive(Clone)]
pub struct AppState {
    pub sys: SharedSystem,
    pub components: SharedComponents,
    pub disks: SharedDisks,
    pub networks: SharedNetworks,
    pub hostname: String,
    /// ebbtop P3a: agent build, reported by `--version`, the discovery
    /// responder and the metrics frame alike.
    pub agent_version: String,
    /// ebbtop P3a: random per-boot nonce. Minted once in `new()`; a client
    /// that sees it change knows the agent restarted.
    pub boot_nonce: String,

    // For correct per-process CPU% using /proc deltas (Linux only path uses this tracker)
    #[cfg(target_os = "linux")]
    pub proc_cpu: Arc<Mutex<ProcCpuTracker>>,

    // Process name caching and vector reuse for non-Linux to reduce allocations
    #[cfg(not(target_os = "linux"))]
    pub proc_cache: Arc<Mutex<ProcessCache>>,

    // Connection tracking (to allow future idle sleeps if desired)
    pub client_count: Arc<AtomicUsize>,

    pub auth_token: Option<String>,
    /// ebbtop P3a: pairing-code and issued-client store (files in
    /// `pairing::state_dir()`). Read on every ws upgrade; writes are atomic
    /// renames, so a reader never sees a half-written store.
    pub pairing: Arc<crate::pairing::PairingStore>,
    /// Serialises `/pair` exchanges so two concurrent requests cannot both
    /// consume one code.
    pub pair_lock: Arc<tokio::sync::Mutex<()>>,
    /// `/pair` per-source and global rate limit: the endpoint is
    /// unauthenticated by design, so a wrong-guess flood must not become a
    /// fsync storm on the state directory.
    pub pair_rate: Arc<std::sync::Mutex<crate::pairing::PairRateLimit>>,
    /// ebbtop 0.5.1: the pushed-upgrade endpoint's gate, tools, state
    /// directory and journal. Off unless `EBBTOP_ALLOW_REMOTE_UPGRADE=1`.
    pub upgrade: crate::upgrade::UpgradeConfig,
    /// Serialises `/agent-upgrade` requests so two pushes cannot both stage
    /// and both start a unit.
    pub upgrade_lock: Arc<tokio::sync::Mutex<()>>,
    // GPU negative cache (WS1: time-aware, re-probed via
    // `metrics::gpu_probe_due`). gpu_checked=true after first attempt;
    // gpu_present reflects the last due probe; gpu_last_probe stamps it
    // (io_last precedent below).
    pub gpu_checked: Arc<AtomicBool>,
    pub gpu_present: Arc<AtomicBool>,
    pub gpu_last_probe: Arc<Mutex<Instant>>,

    // Lightweight on-demand caches (TTL based) to cap CPU under bursty polling.
    pub cache_metrics: Arc<Mutex<CacheEntry<crate::types::Metrics>>>,
    pub cache_disks: Arc<Mutex<CacheEntry<Vec<crate::types::DiskInfo>>>>,
    pub cache_processes: Arc<Mutex<CacheEntry<crate::types::ProcessesPayload>>>,
    /// Per-process IO rate tracker (issue 57 wire path): primed and
    /// sampled at most every 5s inside `collect_processes_all`.
    #[cfg(target_os = "linux")]
    pub io_tracker: Arc<Mutex<crate::io_rate::IoRateTracker>>,
    /// Last IO collection instant, for the 5s cadence gate above.
    #[cfg(target_os = "linux")]
    pub io_last: Arc<Mutex<Instant>>,
    /// Rates from the last due IO pass, re-stamped onto every 1s
    /// collect between refreshes. Without this the 1s frames between
    /// 5s passes would carry `None` and the IO columns would flicker
    /// to unavailable in 4 of every 5 frames.
    #[cfg(target_os = "linux")]
    pub io_rates: Arc<Mutex<Vec<crate::io_sample::Row>>>,

    // Process detail caches (per-PID)
    pub cache_process_metrics:
        Arc<Mutex<HashMap<u32, CacheEntry<crate::types::ProcessMetricsResponse>>>>,
    pub cache_journal_entries: Arc<Mutex<HashMap<u32, CacheEntry<crate::types::JournalResponse>>>>,

    // Read-only container labels, refreshed at most every 30 s.
    pub cache_container_labels: Arc<Mutex<CacheEntry<crate::containers::ContainerLabels>>>,

    /// ebbtop #137: whether in-server spike recording is on, resolved from
    /// `EBBTOP_AGENT_SPIKE_RECORD` at construction (default off). `main`
    /// downgrades it to false if the recorder task cannot start, so a client
    /// is never told "on" for a host that is not recording. An `AtomicBool`
    /// rather than a plain field because the flag is read on every
    /// `get_spike_observations` and written once at startup.
    pub spike_record: Arc<AtomicBool>,
}

/// TTL-gated value behind a std Mutex, for `static` caches on hot paths.
/// Replaces the hand-rolled TempCache/GpuCache/refresh-timestamp statics
/// that each reimplemented the same at/value pair.
pub struct TtlCell<T> {
    inner: std::sync::Mutex<CacheEntry<T>>,
}

impl<T: Clone> Default for TtlCell<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T: Clone> TtlCell<T> {
    pub const fn new() -> Self {
        Self {
            inner: std::sync::Mutex::new(CacheEntry::new()),
        }
    }
    /// The stored value, only while fresh. Poisoned lock reads as a miss.
    pub fn get_fresh(&self, ttl: Duration) -> Option<T> {
        let g = self.inner.lock().ok()?;
        if g.is_fresh(ttl) {
            g.value.clone()
        } else {
            None
        }
    }
    pub fn set(&self, v: T) {
        if let Ok(mut g) = self.inner.lock() {
            g.set(v);
        }
    }
    /// True exactly once per TTL window: restamps and tells the caller to do
    /// the refresh. Atomic check-and-stamp so concurrent callers don't both
    /// refresh.
    pub fn claim_stale(&self, ttl: Duration) -> bool {
        let Ok(mut g) = self.inner.lock() else {
            return false;
        };
        if g.at.is_none_or(|t| t.elapsed() >= ttl) {
            g.at = Some(Instant::now());
            true
        } else {
            false
        }
    }
}

#[derive(Clone, Debug)]
pub struct CacheEntry<T> {
    pub at: Option<Instant>,
    pub value: Option<T>,
}

impl<T> Default for CacheEntry<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T> CacheEntry<T> {
    pub const fn new() -> Self {
        Self {
            at: None,
            value: None,
        }
    }
    pub fn is_fresh(&self, ttl: Duration) -> bool {
        self.at.is_some_and(|t| t.elapsed() < ttl) && self.value.is_some()
    }
    pub fn set(&mut self, v: T) {
        self.value = Some(v);
        self.at = Some(Instant::now());
    }
    pub fn get(&self) -> Option<&T> {
        self.value.as_ref()
    }
}

impl Default for AppState {
    fn default() -> Self {
        Self::new()
    }
}

impl AppState {
    pub fn new() -> Self {
        Self::with_pairing_dir(crate::pairing::state_dir())
    }

    /// Test/embedding constructor: identical state, explicit pairing
    /// directory instead of the `EBBTOP_STATE_DIR` resolution.
    pub fn with_pairing_dir(dir: impl Into<std::path::PathBuf>) -> Self {
        let dir = dir.into();
        let sys = System::new();
        let components = Components::new_with_refreshed_list();
        let disks = Disks::new_with_refreshed_list();
        let networks = Networks::new_with_refreshed_list();
        // Resolved before the struct literal: `dir` moves into the pairing
        // store, and the pushed-upgrade endpoint roots `updates/` at the same
        // state directory.
        let upgrade = crate::upgrade::UpgradeConfig::from_env(dir.clone());

        Self {
            sys: Arc::new(Mutex::new(sys)),
            components: Arc::new(Mutex::new(components)),
            disks: Arc::new(Mutex::new(disks)),
            networks: Arc::new(Mutex::new(networks)),
            hostname: System::host_name().unwrap_or_else(|| "unknown".into()),
            agent_version: env!("CARGO_PKG_VERSION").to_string(),
            boot_nonce: crate::secret::nonce(),
            #[cfg(target_os = "linux")]
            proc_cpu: Arc::new(Mutex::new(ProcCpuTracker::default())),
            #[cfg(not(target_os = "linux"))]
            proc_cache: Arc::new(Mutex::new(ProcessCache::default())),
            client_count: Arc::new(AtomicUsize::new(0)),
            auth_token: std::env::var("EBBTOP_TOKEN")
                .or_else(|_| std::env::var("SOCKTOP_TOKEN"))
                .ok()
                .filter(|s| !s.is_empty()),
            pairing: Arc::new(crate::pairing::PairingStore::new(dir)),
            pair_lock: Arc::new(tokio::sync::Mutex::new(())),
            pair_rate: Arc::new(std::sync::Mutex::new(crate::pairing::PairRateLimit::new())),
            upgrade,
            upgrade_lock: Arc::new(tokio::sync::Mutex::new(())),
            gpu_checked: Arc::new(AtomicBool::new(false)),
            gpu_present: Arc::new(AtomicBool::new(false)),
            gpu_last_probe: Arc::new(Mutex::new(Instant::now())),
            cache_metrics: Arc::new(Mutex::new(CacheEntry::new())),
            cache_disks: Arc::new(Mutex::new(CacheEntry::new())),
            cache_processes: Arc::new(Mutex::new(CacheEntry::new())),
            #[cfg(target_os = "linux")]
            io_tracker: Arc::new(Mutex::new(crate::io_rate::IoRateTracker::new())),
            #[cfg(target_os = "linux")]
            io_last: Arc::new(Mutex::new(Instant::now())),
            #[cfg(target_os = "linux")]
            io_rates: Arc::new(Mutex::new(Vec::new())),
            cache_process_metrics: Arc::new(Mutex::new(HashMap::new())),
            cache_journal_entries: Arc::new(Mutex::new(HashMap::new())),
            cache_container_labels: Arc::new(Mutex::new(CacheEntry::new())),
            spike_record: Arc::new(AtomicBool::new(crate::observations::enabled_from_env())),
        }
    }

    /// Decide what a connection may do, from the token it presented.
    ///
    /// The operator's manual token keeps exactly the behaviour it had before
    /// P3a (`Some(expected)` and an equal presented token) — but the compare is
    /// length-independent constant time (the same helper `/pair` uses), so the
    /// network-facing gate does not leak a prefix match. The only addition is
    /// the enrollment store: a token issued through `/pair` authenticates as
    /// [`AuthScope::ReadOnly`].
    ///
    /// No token configured is no longer the legacy "auth not required, full
    /// scope": it serves read-only only. `platform::startup_policy` already
    /// refuses to start a tokenless agent on anything but loopback, so this
    /// scope only ever applies to a loopback dev run — and even there the
    /// kill path needs a real token.
    pub fn authenticate(&self, presented: Option<&str>) -> Option<AuthScope> {
        match (self.auth_token.as_deref(), presented) {
            (Some(expected), Some(t)) if secret::constant_time_eq(t, expected) => {
                Some(AuthScope::Full)
            }
            (Some(_), Some(t)) if self.pairing.authenticate(t).is_some() => {
                Some(AuthScope::ReadOnly)
            }
            // Tokenless (loopback-only, enforced at startup): read-only.
            (None, _) => Some(AuthScope::ReadOnly),
            _ => None,
        }
    }

    /// Decide the WebSocket gate from the two credential carriers (Tier A).
    ///
    /// The handshake `Authorization: Bearer` header is authoritative; the
    /// `?token=` query parameter is a one-release fallback for old clients,
    /// consulted only when the header is absent. A present-but-malformed
    /// header, or header and query tokens that differ, is refused without
    /// trying the other carrier — trying both under `authenticate`'s
    /// operator priority would let one carrier silently upgrade the scope
    /// the other presented. Equal carriers accept. A tokenless agent keeps
    /// its read-only-for-anyone behaviour before any conflict check.
    /// Query fallback removal is a later release, sequenced after the
    /// cockpit-360 `ebbtop-core` pin bump (see the WS4 report).
    pub fn authenticate_carriers(
        &self,
        header: crate::upgrade::Bearer<'_>,
        query: Option<&str>,
    ) -> Option<AuthScope> {
        if self.auth_token.is_none() {
            return Some(AuthScope::ReadOnly);
        }
        match header {
            crate::upgrade::Bearer::Malformed => None,
            crate::upgrade::Bearer::Token(t) => match query {
                Some(q) if !secret::constant_time_eq(t, q) => None,
                _ => self.authenticate(Some(t)),
            },
            crate::upgrade::Bearer::Absent => self.authenticate(query),
        }
    }

    /// The spike-observation file for this agent's state directory
    /// (`<state>/spike-observations.jsonl`). The path is resolved, not
    /// created: reading observations on a host that never recorded must not
    /// bring a file into existence.
    pub fn observations_path(&self) -> std::path::PathBuf {
        self.pairing.dir().join(crate::observations::FILE_NAME)
    }
}

/// The operator-only credential decision for the pushed-upgrade endpoint.
///
/// `AppState::authenticate` gives the operator match priority and never
/// consults the pairing store, which is right for the WebSocket gate but
/// wrong for a route that can replace the agent binary: a credential that is
/// deliberately configured in **both** stores would inherit full scope.
/// This decision refuses that overlap instead.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OperatorAuth {
    /// The operator token, and not a credential held in `clients.json`.
    Operator,
    /// A `/pair` credential, or an operator token that is also one. Either
    /// way the endpoint refuses: a paired identity is read-only.
    ReadOnly,
    /// Matched neither store (including an agent with no operator token, where
    /// no operator credential can exist at all).
    Missing,
}

impl AppState {
    /// Decide whether `presented` may use the pushed-upgrade endpoint.
    ///
    /// The rule is the operator token **and** absence from `clients.json`:
    ///
    /// * operator token, not paired -> [`OperatorAuth::Operator`];
    /// * present in `clients.json` (paired only, or paired *and* operator)
    ///   -> [`OperatorAuth::ReadOnly`];
    /// * anything else -> [`OperatorAuth::Missing`].
    ///
    /// The token is compared with the same constant-time helper the rest of
    /// the agent uses, and is never logged or echoed.
    pub fn authenticate_operator(&self, presented: Option<&str>) -> OperatorAuth {
        let Some(t) = presented.filter(|t| !t.is_empty()) else {
            return OperatorAuth::Missing;
        };
        // One read, and a store that cannot be read fails closed: the whole
        // point of this decision is to prove the token is not paired, which an
        // unreadable store cannot do. Two reads would leave a window in which
        // the second one fails and the caller silently falls back to empty.
        let paired = match self.pairing.authenticate_checked(t) {
            Ok(scope) => scope.is_some(),
            Err(crate::pairing::StoreUnreadable) => return OperatorAuth::ReadOnly,
        };
        let operator = self
            .auth_token
            .as_deref()
            .is_some_and(|expected| secret::constant_time_eq(t, expected));
        match (operator, paired) {
            (true, false) => OperatorAuth::Operator,
            (_, true) => OperatorAuth::ReadOnly,
            (false, false) => OperatorAuth::Missing,
        }
    }
}

/// What an authenticated connection may ask for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthScope {
    /// The operator's manual token: the whole protocol, including `kill:`.
    Full,
    /// A token issued by `/pair`: read-only monitoring, never `kill:`.
    ReadOnly,
}

impl AuthScope {
    pub fn allows_kill(self) -> bool {
        matches!(self, AuthScope::Full)
    }

    /// Process detail carries the command line, working directory and
    /// executable path. `/proc/<pid>/cmdline` is world-readable on a default
    /// host, so a paired teammate token must not reach it.
    pub fn allows_process_detail(self) -> bool {
        matches!(self, AuthScope::Full)
    }

    /// Journal entries can repeat the same command lines and secrets.
    pub fn allows_journal(self) -> bool {
        matches!(self, AuthScope::Full)
    }

    /// Recorded spike observations (issue #137) are operator-only.
    ///
    /// A record carries a process name, its workload key and its CPU/RSS
    /// history for a process that may already have exited. The live
    /// `get_processes` list a paired token does get is a snapshot of what is
    /// running now; this is a retrospective inventory of what ran, which is
    /// the same class of thing per-process detail and journal entries are,
    /// and both of those are already refused for a read-only token. Keeping
    /// the three refusals in one class is the point: a paired monitoring
    /// credential must not become a process-attribution audit trail.
    ///
    /// A tokenless agent has no operator credential at all, so this is
    /// refused there too (see [`AppState::authenticate`]).
    pub fn allows_observations(self) -> bool {
        matches!(self, AuthScope::Full)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_unreadable_client_store_fails_closed_for_the_upgrade_endpoint() {
        let dir = tempfile::tempdir().unwrap();
        let mut st = AppState::with_pairing_dir(dir.path());
        st.auth_token = Some("operator-token".into());
        // The store exists but cannot be parsed, so the endpoint cannot prove
        // the operator token is not also a paired one.
        std::fs::write(dir.path().join(crate::pairing::CLIENTS_FILE), b"{not json").unwrap();
        assert_eq!(
            st.authenticate_operator(Some("operator-token")),
            OperatorAuth::ReadOnly
        );
    }

    /// A credential deliberately configured in both stores must not reach
    /// operator scope for the pushed-upgrade endpoint, while the ordinary
    /// WebSocket gate keeps its documented operator priority.
    #[test]
    fn a_credential_in_both_stores_is_refused_as_operator() {
        let dir = tempfile::tempdir().unwrap();
        let mut st = AppState::with_pairing_dir(dir.path());
        let rec = st.pairing.issue(Some("laptop")).unwrap();
        // The same credential is now the operator token and a paired one.
        st.auth_token = Some(rec.token.clone());

        assert_eq!(
            st.authenticate_operator(Some(&rec.token)),
            OperatorAuth::ReadOnly
        );
        // The general gate is unchanged: the operator match still wins there.
        assert_eq!(st.authenticate(Some(&rec.token)), Some(AuthScope::Full));
    }

    #[test]
    fn the_operator_credential_must_be_absent_from_the_pairing_store() {
        let dir = tempfile::tempdir().unwrap();
        let mut st = AppState::with_pairing_dir(dir.path());
        st.auth_token = Some("manual".into());

        // The operator token, on its own: admitted.
        assert_eq!(
            st.authenticate_operator(Some("manual")),
            OperatorAuth::Operator
        );
        // A paired credential: read-only, never operator.
        let rec = st.pairing.issue(Some("laptop")).unwrap();
        assert_eq!(
            st.authenticate_operator(Some(&rec.token)),
            OperatorAuth::ReadOnly
        );
        // A prefix, a suffix and an unknown token match nothing.
        assert_eq!(
            st.authenticate_operator(Some("manua")),
            OperatorAuth::Missing
        );
        assert_eq!(
            st.authenticate_operator(Some("manualx")),
            OperatorAuth::Missing
        );
        assert_eq!(st.authenticate_operator(Some("")), OperatorAuth::Missing);
        assert_eq!(st.authenticate_operator(None), OperatorAuth::Missing);

        // An agent with no operator token has no operator credential at all.
        let dir = tempfile::tempdir().unwrap();
        let st = AppState::with_pairing_dir(dir.path());
        assert_eq!(
            st.authenticate_operator(Some("manual")),
            OperatorAuth::Missing
        );
    }

    #[test]
    fn manual_token_is_full_scope_and_unchanged() {
        let dir = tempfile::tempdir().unwrap();
        let mut st = AppState::with_pairing_dir(dir.path());
        st.auth_token = Some("manual".into());
        assert_eq!(st.authenticate(Some("manual")), Some(AuthScope::Full));
        assert_eq!(st.authenticate(Some("wrong")), None);
        assert_eq!(st.authenticate(None), None);
        assert!(st.authenticate(Some("manual")).unwrap().allows_kill());
        assert!(
            st.authenticate(Some("manual"))
                .unwrap()
                .allows_process_detail()
        );
        assert!(st.authenticate(Some("manual")).unwrap().allows_journal());
    }

    #[test]
    fn issued_token_is_read_only_and_verified_against_the_same_store() {
        let dir = tempfile::tempdir().unwrap();
        let mut st = AppState::with_pairing_dir(dir.path());
        st.auth_token = Some("manual".into());
        let rec = st.pairing.issue(Some("laptop")).unwrap();
        let scope = st.authenticate(Some(&rec.token)).unwrap();
        assert_eq!(scope, AuthScope::ReadOnly);
        assert!(!scope.allows_kill());
        assert!(!scope.allows_process_detail());
        assert!(!scope.allows_journal());
    }

    #[test]
    fn no_configured_token_serves_read_only_only() {
        let dir = tempfile::tempdir().unwrap();
        let mut st = AppState::with_pairing_dir(dir.path());
        st.auth_token = None;
        assert_eq!(st.authenticate(None), Some(AuthScope::ReadOnly));
        assert_eq!(st.authenticate(Some("anything")), Some(AuthScope::ReadOnly));
        // The kill path is never reachable without a configured token.
        assert!(!st.authenticate(None).unwrap().allows_kill());
    }

    #[test]
    fn carrier_resolution_prefers_the_header_and_never_tries_both() {
        use crate::upgrade::Bearer;
        let dir = tempfile::tempdir().unwrap();
        let mut st = AppState::with_pairing_dir(dir.path());
        st.auth_token = Some("manual".into());
        let rec = st.pairing.issue(Some("laptop")).unwrap();

        // Header only: operator full, paired read-only (scope unchanged).
        assert_eq!(
            st.authenticate_carriers(Bearer::Token("manual"), None),
            Some(AuthScope::Full)
        );
        assert_eq!(
            st.authenticate_carriers(Bearer::Token(&rec.token), None),
            Some(AuthScope::ReadOnly)
        );
        // Query fallback (one release): same decisions from the query alone.
        assert_eq!(
            st.authenticate_carriers(Bearer::Absent, Some("manual")),
            Some(AuthScope::Full)
        );
        assert_eq!(
            st.authenticate_carriers(Bearer::Absent, Some(&rec.token)),
            Some(AuthScope::ReadOnly)
        );
        // Equal carriers accept; differing carriers are refused in both
        // directions — never an operator upgrade via the other carrier.
        assert_eq!(
            st.authenticate_carriers(Bearer::Token("manual"), Some("manual")),
            Some(AuthScope::Full)
        );
        assert_eq!(
            st.authenticate_carriers(Bearer::Token("manual"), Some("wrong")),
            None
        );
        assert_eq!(
            st.authenticate_carriers(Bearer::Token("wrong"), Some("manual")),
            None
        );
        assert_eq!(
            st.authenticate_carriers(Bearer::Token(&rec.token), Some("manual")),
            None
        );
        // A malformed header is authoritative: a valid query does not rescue it.
        assert_eq!(
            st.authenticate_carriers(Bearer::Malformed, Some("manual")),
            None
        );
        assert_eq!(st.authenticate_carriers(Bearer::Malformed, None), None);
        // Neither carrier with a configured token refuses, as before.
        assert_eq!(st.authenticate_carriers(Bearer::Absent, None), None);
    }

    #[test]
    fn carrier_resolution_tokenless_shortcut_precedes_conflict() {
        use crate::upgrade::Bearer;
        let dir = tempfile::tempdir().unwrap();
        let mut st = AppState::with_pairing_dir(dir.path());
        st.auth_token = None;
        // Tokenless loopback behaviour is preserved exactly: read-only for
        // any presentation, conflicting carriers included.
        assert_eq!(
            st.authenticate_carriers(Bearer::Malformed, Some("anything")),
            Some(AuthScope::ReadOnly)
        );
        assert_eq!(
            st.authenticate_carriers(Bearer::Token("a"), Some("b")),
            Some(AuthScope::ReadOnly)
        );
        assert_eq!(
            st.authenticate_carriers(Bearer::Absent, None),
            Some(AuthScope::ReadOnly)
        );
    }

    /// Spike observations are operator-only: a paired read-only token is
    /// refused exactly like detail and journal, and a tokenless agent has no
    /// operator credential at all.
    #[test]
    fn recorded_observations_are_operator_only() {
        let dir = tempfile::tempdir().unwrap();
        let mut st = AppState::with_pairing_dir(dir.path());
        st.auth_token = Some("manual".into());
        let rec = st.pairing.issue(Some("laptop")).unwrap();

        assert!(
            st.authenticate(Some("manual"))
                .unwrap()
                .allows_observations()
        );
        assert!(
            !st.authenticate(Some(&rec.token))
                .unwrap()
                .allows_observations(),
            "a paired token must not read retrospective process attribution"
        );

        // Tokenless: read-only for anyone, so observations stay out of reach.
        let mut tokenless = AppState::with_pairing_dir(dir.path());
        tokenless.auth_token = None;
        assert!(!tokenless.authenticate(None).unwrap().allows_observations());
    }

    #[test]
    fn every_process_gets_its_own_nonce() {
        let a = tempfile::tempdir().unwrap();
        let b = tempfile::tempdir().unwrap();
        let sa = AppState::with_pairing_dir(a.path());
        let sb = AppState::with_pairing_dir(b.path());
        assert_eq!(sa.boot_nonce.len(), 32);
        assert_ne!(sa.boot_nonce, sb.boot_nonce);
        assert!(!sa.agent_version.is_empty());
    }
}
