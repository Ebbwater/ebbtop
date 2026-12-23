//! Connection loop: connect, poll on a fixed tick, reconnect with backoff.
//!
//! Never returns. Every outcome is reported as an [`Event`]. The token is
//! never placed in an event or error string.
//!
//! Phase 2 kill jobs arrive on a channel and are sent between ticks on the
//! *same* connection (one request in flight, exactly like metrics), so the
//! 1 s poll loop is untouched. A kill reply that times out drops the
//! connection: the next frame could otherwise be misread as a metrics
//! reply, and the reconnect re-establishes frame alignment.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use futures_util::{SinkExt, StreamExt};
use tokio::sync::mpsc::UnboundedReceiver;
use tokio::time::{MissedTickBehavior, timeout};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::{Request, header};

/// Inbound message cap for the client's WebSocket. Real agent frames are
/// 10-100 KB compressed (inflate is capped at 32 MiB in `wire`), and the
/// largest legitimate request is a handful of bytes; tungstenite's 64 MiB
/// default would let a hostile agent park a 64 MiB buffer per message
/// before the decoder ever sees it. 4 MiB is ~40x the largest real frame.
const MAX_WS_MESSAGE: usize = 4 * 1024 * 1024;

// The struct is #[non_exhaustive] upstream, so it cannot be built with a
// struct expression from here; mutate the default instead.
#[allow(clippy::field_reassign_with_default)]
fn ws_config() -> tokio_tungstenite::tungstenite::protocol::WebSocketConfig {
    let mut cfg = tokio_tungstenite::tungstenite::protocol::WebSocketConfig::default();
    cfg.max_message_size = Some(MAX_WS_MESSAGE);
    cfg
}

use crate::wire::{
    self, ContainerLabels, DetailReply, DiskInfo, Frame, KillJob, KillResult, Metrics,
    ProcessMetricsResponse, Processes, SpikeObservations,
};
use serde::{Deserialize, Serialize};

/// `detail_pid` value meaning "no pid selected". PIDs are below 2^22 on
/// Linux, so u32::MAX can never be a real pid.
pub const NO_DETAIL_PID: u32 = u32::MAX;

/// Wire value of a read-only credential scope, as the `/pair` reply spells it
/// (`"scope":"read_only"`).
pub const SCOPE_READ_ONLY: &str = "read_only";

/// The refusal reason a read-only token gets for `kill:`, per-process detail
/// and journal entries. Must equal the agent's `kill::ERR_READ_ONLY_SCOPE`;
/// an agent test pins the two strings together.
pub const ERR_READ_ONLY_SCOPE: &str = "read-only token scope";

/// The neutral close text [`read_reply`] emits when the agent closes before
/// answering. Shared by classification and the run loop's legacy-carrier
/// fallback so the marker is never duplicated as a literal.
pub(crate) const CLOSED_BEFORE_REPLY: &str = "agent closed the connection before replying";

/// What a stored credential may do with the agent.
///
/// Persisted beside the source (never in the credential store), because it is
/// not a secret and the client needs it *before* it opens a connection: a
/// paired read-only token must not ask for per-process detail or `kill:` at
/// all, which is what stops the one-refusal-per-second loop at its source.
///
/// The default is [`Scope::Full`] so a config written before scopes existed —
/// every manual-token source — keeps exactly the behaviour it had.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Scope {
    /// The operator's manual token: the whole protocol.
    #[default]
    Full,
    /// A token issued by `/pair`: metrics, processes and disks only.
    ReadOnly,
}

impl Scope {
    /// Resolve the `/pair` reply value. An empty or unknown value (an older
    /// agent that issues tokens without the field) resolves to `Full`, the
    /// pre-scope behaviour; a live refusal still downgrades the session.
    pub fn from_wire(raw: &str) -> Self {
        match raw.trim() {
            SCOPE_READ_ONLY => Scope::ReadOnly,
            _ => Scope::Full,
        }
    }

    /// Canonical wire/config spelling: `full` or `read_only`.
    pub fn as_wire(self) -> &'static str {
        match self {
            Scope::Full => "full",
            Scope::ReadOnly => SCOPE_READ_ONLY,
        }
    }

    pub fn is_read_only(self) -> bool {
        matches!(self, Scope::ReadOnly)
    }
}

/// How the token travels in the WebSocket handshake.
///
/// [`TokenCarrier::LegacyQuery`] is a time-boxed compat bridge for agents
/// older than 0.5.3, which only understand `?token=` and silently refuse the
/// `Authorization` header carrier current agents accept. Removal is sequenced
/// after the cockpit-360 pin bump plus one full release overlap, once no
/// supported agent in the field predates 0.5.3.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TokenCarrier {
    /// `Authorization: Bearer <token>` header (current agents, >= 0.5.3).
    Header,
    /// `?token=<token>` query pair, for agents < 0.5.3 only.
    LegacyQuery,
}

impl TokenCarrier {
    pub fn is_legacy(self) -> bool {
        matches!(self, Self::LegacyQuery)
    }

    /// Stable tag for scrubbed logs. Never carries the token itself.
    pub fn tag(self) -> &'static str {
        match self {
            Self::Header => "header",
            Self::LegacyQuery => "legacy-query",
        }
    }
}

#[derive(Clone)]
pub struct ClientConfig {
    /// e.g. `ws://agent-host:45976/ws`
    pub url: String,
    pub token: Option<String>,
    /// What the stored credential is allowed to do. A read-only session never
    /// sends `get_process_metrics:<pid>` and never sends `kill:`, so a paired
    /// client makes no request the agent has to refuse.
    pub scope: Scope,
    /// Set by the session loop the first time the agent refuses a request as
    /// read-only (an old config, or a token whose scope was never stored).
    /// Shared, so the GUI can explain the empty detail pane; the session
    /// reads it every tick, so the loop stops asking after one refusal.
    pub session_read_only: Arc<AtomicBool>,
    /// Set once this client has asked an agent for container labels and got
    /// no reply in time. Shared across reconnects (like `session_read_only`),
    /// so the client never asks that agent again for its lifetime.
    pub labels_unsupported: Arc<AtomicBool>,
    /// Set once the header carrier has been refused with a close before
    /// replying, so later attempts in this client's lifetime use the legacy
    /// `?token=` query carrier for a pre-0.5.3 agent. Shared across
    /// reconnects like `labels_unsupported`; see [`TokenCarrier`].
    pub legacy_carrier: Arc<AtomicBool>,
    /// Set by the GUI when the spike-observations panel needs a fresh answer.
    /// The session swaps it back to false and sends exactly one request per
    /// set, so an open panel never turns into a 1 Hz poll of a 16 MiB file.
    /// A reconnect does not resend: the flag is already clear.
    pub observations_requested: Arc<AtomicBool>,
    /// Set once this client has asked an agent for spike observations and got
    /// no reply in time. Shared across reconnects like `labels_unsupported`,
    /// so a silent or pre-0.5.4 agent is asked once, not once per click.
    pub observations_unsupported: Arc<AtomicBool>,
    /// Poll period. 1000 ms is the design target.
    pub tick: Duration,
    /// Request disks every N ticks.
    pub disks_every: u32,
    /// Per-request reply deadline. A miss drops the connection.
    pub reply_timeout: Duration,
    pub connect_timeout: Duration,
    pub backoff_min: Duration,
    pub backoff_max: Duration,
    /// Selected pid for `get_process_metrics`, shared with the GUI:
    /// `NO_DETAIL_PID` means "not selected, do not poll detail". The GUI
    /// stores here when its `selected` changes; the session loop reads it
    /// once per 1 s tick, so there is no second poll loop and no lock on the
    /// hot path.
    pub detail_pid: Arc<AtomicU32>,
}

impl std::fmt::Debug for ClientConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ClientConfig")
            .field("url", &self.url)
            .field("token", &self.token.as_ref().map(|_| "<set>"))
            .field("tick", &self.tick)
            .finish_non_exhaustive()
    }
}

impl ClientConfig {
    pub fn new(url: impl Into<String>, token: Option<String>) -> Self {
        Self {
            url: url.into(),
            token,
            scope: Scope::Full,
            session_read_only: Arc::new(AtomicBool::new(false)),
            labels_unsupported: Arc::new(AtomicBool::new(false)),
            legacy_carrier: Arc::new(AtomicBool::new(false)),
            observations_requested: Arc::new(AtomicBool::new(false)),
            observations_unsupported: Arc::new(AtomicBool::new(false)),
            tick: Duration::from_millis(1000),
            disks_every: 5,
            reply_timeout: Duration::from_millis(3000),
            connect_timeout: Duration::from_millis(5000),
            backoff_min: Duration::from_millis(500),
            // Short cap: a monitor should be back within a few seconds of the
            // agent returning. A refused connect on the tailnet costs nothing.
            backoff_max: Duration::from_secs(4),
            detail_pid: Arc::new(AtomicU32::new(NO_DETAIL_PID)),
        }
    }

    /// Currently selected pid for per-process detail, if any.
    pub fn detail_selected(&self) -> Option<u32> {
        let v = self.detail_pid.load(Ordering::Relaxed);
        (v != NO_DETAIL_PID).then_some(v)
    }

    /// True when this connection must not ask for per-process detail or send
    /// `kill:`: the stored scope says read-only, or the agent refused one on
    /// this session already.
    pub fn read_only(&self) -> bool {
        self.scope.is_read_only() || self.session_read_only.load(Ordering::Relaxed)
    }

    /// Mark this session read-only after a refusal. Returns true the first
    /// time only, so the caller emits one event per session.
    pub fn mark_read_only(&self) -> bool {
        !self.session_read_only.swap(true, Ordering::Relaxed)
    }

    /// The token carrier the next handshake must use: the legacy query
    /// carrier once [`ClientConfig::mark_legacy_carrier`] has fired, the
    /// header carrier otherwise.
    pub fn carrier(&self) -> TokenCarrier {
        if self.legacy_carrier.load(Ordering::Relaxed) {
            TokenCarrier::LegacyQuery
        } else {
            TokenCarrier::Header
        }
    }

    /// Switch later handshakes to the legacy query carrier after the header
    /// carrier was refused. Returns true the first time only, mirroring
    /// [`ClientConfig::mark_read_only`].
    pub fn mark_legacy_carrier(&self) -> bool {
        !self.legacy_carrier.swap(true, Ordering::Relaxed)
    }

    /// Ask the next tick for one spike-observations reply. One-shot: the
    /// session clears the flag before it sends, so a dropped or refused reply
    /// never becomes a retry loop.
    pub fn request_spike_observations(&self) {
        self.observations_requested.store(true, Ordering::Relaxed);
    }
}

#[derive(Debug, Clone)]
#[allow(clippy::large_enum_variant)] // a few events per second
pub enum Event {
    Connecting {
        attempt: u32,
    },
    Connected,
    Disconnected {
        reason: String,
        retry_in: Duration,
    },
    Metrics {
        m: Metrics,
        recv_ms: u64,
    },
    Processes {
        p: Processes,
        recv_ms: u64,
    },
    Disks {
        d: Vec<DiskInfo>,
        recv_ms: u64,
    },
    /// Read-only container labels, refreshed every 30 ticks.
    ContainerLabels {
        labels: ContainerLabels,
        recv_ms: u64,
    },
    ProcessDetail {
        d: ProcessMetricsResponse,
        recv_ms: u64,
    },
    /// Phase 2 kill reply (ok, or the agent's refusal reason).
    KillResult {
        r: KillResult,
        recv_ms: u64,
    },
    /// One answer to an on-demand `get_spike_observations` request. Data,
    /// a read-only refusal, an unsupported agent, and a failed request are
    /// kept apart so the panel never renders absence as "no spikes".
    SpikeObservations {
        outcome: ObservationsOutcome,
        recv_ms: u64,
    },
    /// This session's credential turned out to be read-only (the agent
    /// refused a request, or the stored scope said so). Emitted once per
    /// session; the detail pane explains it and the kill action is disabled.
    ReadOnlySession,
    /// This session authenticated with the legacy `?token=` query carrier
    /// because the agent predates header auth (< 0.5.3). Emitted once per
    /// session, after `Connected`, mirroring `ReadOnlySession`.
    LegacyCarrier,
}

/// The outcome of one spike-observations request. `Failed` carries an already
/// redacted reason: the token is never in it and the URL is never attached.
#[derive(Debug, Clone, PartialEq)]
pub enum ObservationsOutcome {
    Data(Box<SpikeObservations>),
    Refused(String),
    /// The agent predates the call, or it never answered and was marked so.
    Unsupported,
    Failed(String),
}

pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Agent TCP port. The wizard assumes it when the user types a bare host.
pub const AGENT_PORT: u16 = 45976;

/// Agent token shape: 32 random bytes hex (64 hex chars) in `ebbtop.token`.
pub const AGENT_TOKEN_HEX_LEN: usize = 64;

/// Normalize what the user typed into a full `ws(s)://host:port/path` URL.
///
/// Accepts a bare hostname/IP (`host-a`), `host:port`, or a full URL.
/// Missing scheme defaults to `ws://`, missing port to [`AGENT_PORT`],
/// and an empty/`/` path to `/ws`. An explicit `wss://`, port, or path is
/// kept. Leading/trailing whitespace is ignored.
pub fn normalize_base_url(raw: &str) -> anyhow::Result<String> {
    let t = raw.trim();
    anyhow::ensure!(
        !t.is_empty(),
        "URL is empty: enter a host like 192.168.1.10 or ws://host:45976/ws"
    );
    let with_scheme = if t.contains("://") {
        t.to_string()
    } else {
        format!("ws://{t}")
    };
    let mut u =
        url::Url::parse(&with_scheme).map_err(|e| anyhow::anyhow!("bad URL {raw:?}: {e}"))?;
    match u.scheme() {
        "ws" | "wss" => {}
        s => anyhow::bail!("bad URL: scheme {s:?} must be ws:// or wss://"),
    }
    if u.host_str().unwrap_or("").is_empty() {
        anyhow::bail!("bad URL {raw:?}: missing host");
    }
    if u.port().is_none() {
        u.set_port(Some(AGENT_PORT))
            .map_err(|_| anyhow::anyhow!("bad URL {raw:?}: cannot set port"))?;
    }
    if u.path().is_empty() || u.path() == "/" {
        u.set_path("/ws");
    }
    Ok(u.as_str().to_string())
}

/// Strip surrounding whitespace (including pasted newlines) from a token.
/// Internal whitespace is dropped too: tokens are one hex word.
pub fn clean_token(raw: &str) -> String {
    raw.split_whitespace().collect()
}

/// Advisory shape check for a cleaned token. `None` means it looks like an
/// agent token; `Some(msg)` is a warning, never an error (old tokens and
/// test values still connect).
pub fn token_warning(cleaned: &str) -> Option<String> {
    if cleaned.is_empty() {
        return None;
    }
    let hex =
        cleaned.len() == AGENT_TOKEN_HEX_LEN && cleaned.bytes().all(|b| b.is_ascii_hexdigit());
    if hex {
        None
    } else {
        Some(
            "token looks unusual: the agent token is 64 hex characters from ebbtop.token"
                .to_string(),
        )
    }
}

/// Build the connect URL. The base is normalized first (see
/// [`normalize_base_url`]), so a bare hostname works everywhere a full URL
/// does.
///
/// The `token` argument is retained for source compatibility but is
/// deliberately **not** placed in the URL: since Tier A the credential
/// travels in the `Authorization: Bearer` handshake header (see
/// `connect_request`), never in the query string. Any `token` pair already
/// present in a pasted base URL is stripped, so this URL is safe to log or
/// echo and cannot trip the agent's carrier-conflict refusal. Callers that
/// connect must use [`connect_request`]; this function only normalizes.
pub fn connect_url(base: &str, _token: Option<&str>) -> anyhow::Result<url::Url> {
    let normalized = normalize_base_url(base)?;
    let mut u = url::Url::parse(&normalized)?;
    if u.query().is_some() {
        let kept: Vec<(String, String)> = u
            .query_pairs()
            .filter(|(k, _)| k != "token")
            .map(|(k, v)| (k.into_owned(), v.into_owned()))
            .collect();
        u.set_query(None);
        for (k, v) in &kept {
            u.query_pairs_mut().append_pair(k, v);
        }
    }
    Ok(u)
}

/// Build the WebSocket handshake request: a normalized URL (never carrying
/// the token) plus, when a token is present, an
/// `Authorization: Bearer <token>` header. Converting the URL string via
/// `IntoClientRequest` builds the same standard handshake headers the old
/// `connect_async(url.as_str())` path built; only the credential carrier
/// changes. A token that is not a valid header value (e.g. contains CR/LF)
/// fails here, before any socket is opened.
fn connect_request(base: &str, token: Option<&str>) -> anyhow::Result<Request<()>> {
    let url = connect_url(base, None)?;
    let mut req = url.as_str().into_client_request()?;
    if let Some(t) = token.filter(|t| !t.is_empty()) {
        req.headers_mut()
            .insert(header::AUTHORIZATION, format!("Bearer {t}").parse()?);
    }
    Ok(req)
}

/// Build the handshake request for one [`TokenCarrier`]. Exactly one carrier
/// is ever used per request: `Header` is the existing header-only behaviour,
/// while `LegacyQuery` (agents < 0.5.3 only, see [`TokenCarrier`]) puts the
/// token in the `?token=` query pair on the normalized URL from
/// [`connect_url`] — which strips any pasted token first — and sends no
/// `Authorization` header. An empty or absent token uses neither carrier.
pub fn connect_request_with_carrier(
    base: &str,
    token: Option<&str>,
    carrier: TokenCarrier,
) -> anyhow::Result<Request<()>> {
    if carrier.is_legacy() {
        let mut url = connect_url(base, None)?;
        if let Some(t) = token.filter(|t| !t.is_empty()) {
            url.query_pairs_mut().append_pair("token", t);
        }
        return Ok(url.as_str().into_client_request()?);
    }
    connect_request(base, token)
}

/// One-shot connection check: connect, fetch one metrics snapshot, close.
/// Used by the Settings test button and onboarding. Errors never contain
/// the token.
#[derive(Debug, Clone, PartialEq)]
pub struct ProbeOk {
    pub hostname: String,
    /// The carrier that authenticated: `Header`, or `LegacyQuery` when the
    /// agent only answered the legacy `?token=` carrier (pre-0.5.3).
    pub carrier: TokenCarrier,
}

pub async fn probe_once(
    base: &str,
    token: Option<&str>,
    deadline: Duration,
) -> Result<ProbeOk, String> {
    let first = probe_once_with_carrier(base, token, deadline, TokenCarrier::Header).await;
    match first {
        Ok(ok) => Ok(ok),
        Err(e) => {
            let first_err = redact(error_text(&e), token);
            let has_token = token.is_some_and(|t| !t.is_empty());
            if !has_token || ProbeFailure::classify(&first_err) != ProbeFailure::AuthRefused {
                return Err(first_err);
            }
            // A close before replying may be a pre-0.5.3 agent refusing the
            // header carrier it cannot read, not a bad token: retry once on
            // the legacy query carrier. If that also fails, the caller sees
            // the first (header) error, as before.
            match probe_once_with_carrier(base, token, deadline, TokenCarrier::LegacyQuery).await {
                Ok(ok) => Ok(ok),
                Err(_) => Err(first_err),
            }
        }
    }
}

async fn probe_once_with_carrier(
    base: &str,
    token: Option<&str>,
    deadline: Duration,
    carrier: TokenCarrier,
) -> anyhow::Result<ProbeOk> {
    let req = connect_request_with_carrier(base, token, carrier)?;
    let (mut ws, _) = timeout(
        deadline,
        tokio_tungstenite::connect_async_with_config(req, Some(ws_config()), false),
    )
    .await
    .map_err(|_| anyhow::anyhow!("connect timed out"))??;
    let m = request(
        &mut ws,
        "get_metrics",
        "get_metrics",
        deadline,
        wire::decode_metrics,
    )
    .await?;
    Ok(ProbeOk {
        hostname: m.hostname,
        carrier,
    })
}

/// User-facing probe failure: separates token rejection from unreachable
/// agents. Matches the close message `request()` emits for a kicked
/// connection. Kept for callers that only have one line to spend; the
/// structured form is [`Diagnosis`].
pub fn probe_hint(err: &str) -> String {
    if err.contains(CLOSED_BEFORE_REPLY) || err.contains("wrong token") {
        "closed before replying: token refused or agent too old for this client".to_string()
    } else {
        format!("cannot reach agent: {err}")
    }
}

/// Why a one-shot probe failed, as far as the client can tell.
///
/// The agent answers a wrong token by completing the WebSocket upgrade and
/// closing the socket at once (`crates/ebbtop-agent/src/ws.rs`: the token
/// gate upgrades, then `socket.close()`), so "the endpoint took the
/// handshake and closed before replying" is how this product refuses a
/// token. That is an inference, not proof: the wire carries no
/// auth-specific close code or reason, so any other WebSocket service at
/// the same host and port can close the same way. Everything else is
/// classified from the transport error: a refused/DNS/no-route failure never
/// reached the agent, a deadline miss proves nothing about the agent, and a
/// handshake error means something other than the agent answered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProbeFailure {
    /// The endpoint accepted the handshake and closed before answering.
    /// Possible token refusal, but the close alone cannot confirm it.
    AuthRefused,
    /// No path to the endpoint: refused, DNS failure, no route, unreachable.
    Unreachable,
    /// Nothing came back inside the deadline. A firewall drop, a VPN that is
    /// down and a hung agent all look like this, so it stays ambiguous.
    Timeout,
    /// Something answered, but not the EbbTop agent protocol (wrong port or
    /// path, a plain HTTP server, a proxy).
    NotAgent,
    /// Any other failure: the detail is all the evidence there is.
    Ambiguous,
}

impl ProbeFailure {
    /// Stable tag for log lines and tests.
    pub fn tag(self) -> &'static str {
        match self {
            Self::AuthRefused => "auth-refused",
            Self::Unreachable => "unreachable",
            Self::Timeout => "timeout",
            Self::NotAgent => "not-agent",
            Self::Ambiguous => "ambiguous",
        }
    }

    /// Short label for the UI: what happened, in the user's terms.
    pub fn headline(self) -> &'static str {
        match self {
            Self::AuthRefused => "Closed right after the handshake",
            Self::Unreachable => "No route to the agent",
            Self::Timeout => "No answer in time",
            Self::NotAgent => "Not the EbbTop agent",
            Self::Ambiguous => "Connection failed",
        }
    }

    /// One concrete next action, distinct per class so a user is never told
    /// to "check everything" for a failure that already has an answer.
    pub fn next_action(self) -> &'static str {
        match self {
            Self::AuthRefused => {
                "EbbTop infers this from one observation: the endpoint accepted the WebSocket \
                 handshake and closed at once. Both token carriers have already been tried \
                 where a token was supplied — the Authorization header and the legacy \
                 `?token=` query — so a refused token is only one possibility, not proof: \
                 another WebSocket service at that host and port can close the same way. \
                 Confirm the host and port point at the EbbTop agent (default port 45976) \
                 and confirm the agent version (`systemctl --user status ebbtop-agent` on \
                 the agent host): an agent older than 0.5.3 cannot read the header token \
                 and needs the legacy query carrier, which was also tried here before you \
                 re-pair. Only if the agent version and port are right, re-copy the token \
                 on the agent host (`ssh user@host cat ~/services/ebbtop-agent/ebbtop.token`), \
                 paste it again and Test; if both carriers still fail and the token is \
                 definitely the current one, the agent may have been reinstalled with a \
                 new token."
            }
            Self::Unreachable => {
                "Nothing is reachable at that address. Check the IP or hostname, that this \
                 computer is on the same private network or VPN as the agent, the port \
                 (default 45976), and that the agent is running \
                 (`systemctl --user is-active ebbtop-agent` on the agent host)."
            }
            Self::Timeout => {
                "The address did not answer in time. A firewall rule, a VPN that is down \
                 and a stopped agent all look like this. Confirm the IP, the private \
                 network or VPN, and the port; check \
                 `systemctl --user is-active ebbtop-agent` on the agent host; then Test \
                 again."
            }
            Self::NotAgent => {
                "Something answered, but it is not the EbbTop agent. Check the port \
                 (default 45976) and the path (`/ws`), and that nothing else is listening \
                 there. A bare hostname gets `ws://`, `:45976` and `/ws` added for you."
            }
            Self::Ambiguous => {
                "The connection failed without a clear cause. Check the IP, the private \
                 network or VPN, the port, and the agent status \
                 (`systemctl --user is-active ebbtop-agent` on the agent host), then Test \
                 again."
            }
        }
    }

    /// Classify one probe error string. Order matters: a message can name
    /// more than one symptom, and the most specific evidence wins.
    pub fn classify(err: &str) -> Self {
        let e = err.to_ascii_lowercase();
        if e.contains(CLOSED_BEFORE_REPLY) || e.contains("wrong token") {
            return Self::AuthRefused;
        }
        if e.contains("timed out") || e.contains("no reply within") || e.contains("deadline") {
            return Self::Timeout;
        }
        if e.contains("connection refused")
            || e.contains("failed to lookup address")
            || e.contains("dns error")
            || e.contains("no route to host")
            || e.contains("network is unreachable")
            || e.contains("host is unreachable")
        {
            return Self::Unreachable;
        }
        if e.contains("http error")
            || e.contains("http format")
            || e.contains("missing, duplicated or incorrect header")
            || e.contains("protocol error")
            || e.contains("not a websocket")
            || e.contains("invalid status")
            || e.contains("sec-websocket")
        {
            return Self::NotAgent;
        }
        Self::Ambiguous
    }
}

/// A classified failure plus the scrubbed detail it was derived from.
/// Everything a caller may show, log or copy comes from here, so the token
/// and any token-bearing URL are removed once, in one place.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Diagnosis {
    pub kind: ProbeFailure,
    /// Error chain, token-scrubbed. Never contains the token.
    pub detail: String,
}

impl Diagnosis {
    /// Classify and scrub in one step. Callers that still hold the token
    /// should pass the error through [`redact`] first (as `probe_once` does).
    pub fn from_error(err: &str) -> Self {
        let detail = scrub(err);
        Self {
            kind: ProbeFailure::classify(&detail),
            detail,
        }
    }

    pub fn headline(&self) -> &'static str {
        self.kind.headline()
    }

    pub fn next_action(&self) -> &'static str {
        self.kind.next_action()
    }

    /// Two-block user text: what happened, then what to do.
    pub fn message(&self) -> String {
        format!("{}\n{}", self.headline(), self.next_action())
    }

    /// One log line. Tag + scrubbed detail only: safe to append verbatim.
    pub fn log_line(&self) -> String {
        format!("probe {}: {}", self.kind.tag(), self.detail)
    }
}

/// Replace any `token=<value>` pair with `token=<token>`. Belt and braces
/// for messages built by libraries: it works without knowing the secret.
pub fn scrub(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(i) = rest.find("token=") {
        out.push_str(&rest[..i]);
        out.push_str("token=<token>");
        let after = &rest[i + "token=".len()..];
        let end = after
            .find(|c: char| c == '&' || c == '#' || c == '"' || c == '\'' || c.is_whitespace())
            .unwrap_or(after.len());
        rest = &after[end..];
    }
    out.push_str(rest);
    out
}

/// Drop the token from an error string. `probe_once` applies this before
/// returning, so probe errors are already clean.
pub fn redact(s: String, token: Option<&str>) -> String {
    match token.filter(|t| !t.is_empty()) {
        Some(t) => s.replace(t, "<token>"),
        None => s,
    }
}

/// Error chain joined with ": ", skipping links already contained in the
/// previous one (tungstenite repeats its source in its own message).
pub fn error_text(e: &anyhow::Error) -> String {
    let mut out: Vec<String> = Vec::new();
    for c in e.chain() {
        let t = c.to_string();
        if out.last().is_some_and(|prev| prev.contains(&t)) {
            continue;
        }
        out.push(t);
    }
    out.join(": ")
}

/// Next backoff: doubles from `min`, capped at `max`.
pub fn next_backoff(cur: Duration, min: Duration, max: Duration) -> Duration {
    if cur.is_zero() {
        min
    } else {
        (cur * 2).min(max)
    }
}

pub async fn run<F: FnMut(Event) + Send>(cfg: ClientConfig, emit: F) -> ! {
    run_with_kill(cfg, None, emit).await
}

/// Like [`run`], but kill jobs sent on `kill_rx` are sent on the same
/// connection between ticks. Pass `None` to keep the metrics-only loop.
pub async fn run_with_kill<F: FnMut(Event) + Send>(
    cfg: ClientConfig,
    mut kill_rx: Option<UnboundedReceiver<KillJob>>,
    mut emit: F,
) -> ! {
    let mut attempt = 0u32;
    let mut backoff = Duration::ZERO;
    loop {
        attempt += 1;
        emit(Event::Connecting { attempt });
        let mut got_data = false;
        let carrier_before = cfg.carrier();
        let res = session(&cfg, &mut emit, &mut got_data, kill_rx.as_mut()).await;
        let session_failed = res.is_err();
        if got_data {
            backoff = Duration::ZERO;
            attempt = 0;
        }
        backoff = next_backoff(backoff, cfg.backoff_min, cfg.backoff_max);
        let reason = match res {
            Ok(()) => "closed".to_string(),
            Err(e) => redact(error_text(&e), cfg.token.as_deref()),
        };
        // A pre-0.5.3 agent upgrades then closes on the header carrier it
        // cannot read, before any data: switch this client's later attempts
        // to the legacy query carrier instead of repeating the refusal.
        if session_failed
            && !got_data
            && !carrier_before.is_legacy()
            && reason.contains(CLOSED_BEFORE_REPLY)
        {
            cfg.mark_legacy_carrier();
        }
        emit(Event::Disconnected {
            reason,
            retry_in: backoff,
        });
        tokio::time::sleep(backoff).await;
    }
}

async fn session<F: FnMut(Event)>(
    cfg: &ClientConfig,
    emit: &mut F,
    got_data: &mut bool,
    kill_rx: Option<&mut UnboundedReceiver<KillJob>>,
) -> anyhow::Result<()> {
    let carrier = cfg.carrier();
    let req = connect_request_with_carrier(&cfg.url, cfg.token.as_deref(), carrier)?;
    let (mut ws, _) = timeout(
        cfg.connect_timeout,
        tokio_tungstenite::connect_async_with_config(req, Some(ws_config()), false),
    )
    .await
    .map_err(|_| anyhow::anyhow!("connect timed out"))??;
    emit(Event::Connected);

    let mut tick = tokio::time::interval(cfg.tick);
    tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
    let mut n: u32 = 0;
    // Container labels are an 0.4.1 agent call. An older agent ignores the
    // text it does not know and never replies. Ask only an agent that does not
    // report an older version, and after one unanswered try never ask this
    // agent again (the flag outlives the session; see the timeout arm below).
    let mut labels_supported = !cfg.labels_unsupported.load(Ordering::Relaxed);
    let mut kill_rx = kill_rx;
    // A stored read-only scope is announced up front so the UI can explain the
    // detail pane before the first tick, and a scope discovered from a refusal
    // later is announced in the same way.
    if cfg.read_only() {
        emit(Event::ReadOnlySession);
    }
    // One announcement per legacy-carrier session, mirroring the read-only
    // one above, so the UI can say why this agent needed `?token=`.
    if carrier.is_legacy() {
        emit(Event::LegacyCarrier);
    }
    loop {
        // Between ticks (never mid-reply): serve one queued kill first if
        // one arrived, else wait for the next tick. A job that arrives
        // while a tick is in flight stays queued for the next loop pass.
        let mut job: Option<KillJob> = None;
        match kill_rx.as_deref_mut() {
            Some(rx) => {
                tokio::select! {
                    _ = tick.tick() => {}
                    j = rx.recv() => match j {
                        Some(j) => job = Some(j),
                        None => kill_rx = None, // sender dropped: metrics only
                    },
                }
            }
            None => {
                tick.tick().await;
            }
        }
        if let Some(job) = job {
            // A read-only credential must not put `kill:` on the wire at all:
            // the answer is known here, so the round trip (and the agent's
            // refusal line) is skipped and the UI still gets a result.
            if cfg.read_only() {
                emit(Event::KillResult {
                    r: KillResult {
                        ok: false,
                        pid: job.pid,
                        signal: job.signal.as_str().to_string(),
                        error: Some(ERR_READ_ONLY_SCOPE.to_string()),
                    },
                    recv_ms: now_ms(),
                });
                continue;
            }
            let res = kill_roundtrip(&mut ws, &job, cfg.reply_timeout).await;
            match res {
                Ok(r) => {
                    // A token whose scope the config never learned: the refusal
                    // is the discovery, so stop asking for the rest of the
                    // session instead of repeating it.
                    if r.error.as_deref() == Some(ERR_READ_ONLY_SCOPE) && cfg.mark_read_only() {
                        emit(Event::ReadOnlySession);
                    }
                    emit(Event::KillResult {
                        r,
                        recv_ms: now_ms(),
                    })
                }
                Err(e) => {
                    // Defined error path: report the failure, then drop the
                    // connection so frame alignment is rebuilt on reconnect.
                    let msg = redact(error_text(&e), cfg.token.as_deref());
                    emit(Event::KillResult {
                        r: KillResult {
                            ok: false,
                            pid: job.pid,
                            signal: job.signal.as_str().to_string(),
                            error: Some(msg),
                        },
                        recv_ms: now_ms(),
                    });
                    return Err(e);
                }
            }
            continue;
        }

        let m = request(
            &mut ws,
            "get_metrics",
            "get_metrics",
            cfg.reply_timeout,
            wire::decode_metrics,
        )
        .await?;
        *got_data = true;
        if agent_lacks_container_labels(m.agent_version.as_deref()) {
            labels_supported = false;
        }
        // Keep the version for the on-demand observations gate below, where
        // `m` has already moved into the event.
        let agent_version = m.agent_version.clone();
        emit(Event::Metrics {
            m,
            recv_ms: now_ms(),
        });

        let p = request(
            &mut ws,
            "get_processes",
            "get_processes",
            cfg.reply_timeout,
            wire::decode_processes,
        )
        .await?;
        emit(Event::Processes {
            p,
            recv_ms: now_ms(),
        });

        // Per-process detail: only while a pid is selected, on the same 1 s
        // tick (no second loop), and never on a read-only credential — the
        // agent would refuse every one, which is a journal line and a wasted
        // round trip per second. A pid that died decodes to NotFound and is
        // skipped, not treated as a disconnect. The first refusal marks the
        // session read-only, so a config written before scopes were stored
        // asks exactly once.
        if !cfg.read_only()
            && let Some(pid) = cfg.detail_selected()
        {
            let req = wire::encode_process_metrics_request(pid);
            match request(
                &mut ws,
                &req,
                "get_process_metrics",
                cfg.reply_timeout,
                wire::decode_detail_reply,
            )
            .await?
            {
                DetailReply::Detail(d) => emit(Event::ProcessDetail {
                    d: *d,
                    recv_ms: now_ms(),
                }),
                DetailReply::Refused(err) if err == ERR_READ_ONLY_SCOPE && cfg.mark_read_only() => {
                    emit(Event::ReadOnlySession);
                }
                _ => {}
            }
        }

        if n.is_multiple_of(cfg.disks_every.max(1)) {
            let d = request(
                &mut ws,
                "get_disks",
                "get_disks",
                cfg.reply_timeout,
                wire::decode_disks,
            )
            .await?;
            emit(Event::Disks {
                d,
                recv_ms: now_ms(),
            });
        }
        if labels_supported && n.is_multiple_of(30) {
            match request_or_silence(
                &mut ws,
                wire::encode_container_labels_request(),
                "get_container_labels",
                cfg.reply_timeout,
                wire::decode_container_labels,
            )
            .await?
            {
                Some(labels) => emit(Event::ContainerLabels {
                    labels,
                    recv_ms: now_ms(),
                }),
                // No reply in time. Either an agent without the call, or one
                // that will answer late; a late frame would be read as the
                // next request's reply, so this connection can no longer be
                // trusted to stay in step. Remember the agent does not answer
                // (for this client's lifetime) and reconnect once.
                None => {
                    cfg.labels_unsupported.store(true, Ordering::Relaxed);
                    anyhow::bail!(
                        "get_container_labels: no reply within {} ms; \
                         not asking this agent again",
                        cfg.reply_timeout.as_millis()
                    );
                }
            }
        }
        // On-demand spike observations (#137): one request per GUI click,
        // never a poll. The three locally decidable cases (read-only, a
        // known-silent agent, a pre-0.5.4 agent) answer without putting the
        // text on the wire, so a read-only token never asks at all and an old
        // agent is never desynchronised by a call it does not know.
        if cfg.observations_requested.swap(false, Ordering::Relaxed) {
            let local = if cfg.read_only() {
                Some(ObservationsOutcome::Refused(
                    ERR_READ_ONLY_SCOPE.to_string(),
                ))
            } else if cfg.observations_unsupported.load(Ordering::Relaxed)
                || agent_lacks_spike_observations(agent_version.as_deref())
            {
                Some(ObservationsOutcome::Unsupported)
            } else {
                None
            };
            if let Some(outcome) = local {
                emit(Event::SpikeObservations {
                    outcome,
                    recv_ms: now_ms(),
                });
            } else {
                let reply = request_or_silence(
                    &mut ws,
                    wire::encode_spike_observations_request(),
                    "get_spike_observations",
                    cfg.reply_timeout,
                    wire::decode_spike_observations,
                )
                .await;
                match reply {
                    Ok(Some(wire::SpikeReply::Data(d))) => emit(Event::SpikeObservations {
                        outcome: ObservationsOutcome::Data(d),
                        recv_ms: now_ms(),
                    }),
                    Ok(Some(wire::SpikeReply::Refused(err))) => {
                        let first = cfg.mark_read_only();
                        emit(Event::SpikeObservations {
                            outcome: ObservationsOutcome::Refused(err),
                            recv_ms: now_ms(),
                        });
                        if first {
                            emit(Event::ReadOnlySession);
                        }
                    }
                    Ok(Some(wire::SpikeReply::Unavailable(err))) => {
                        emit(Event::SpikeObservations {
                            outcome: ObservationsOutcome::Failed(err),
                            recv_ms: now_ms(),
                        })
                    }
                    // Silent agent: like labels, a late reply would be read as
                    // the next request's answer. Remember it for this client's
                    // lifetime and rebuild frame alignment once.
                    Ok(None) => {
                        cfg.observations_unsupported.store(true, Ordering::Relaxed);
                        emit(Event::SpikeObservations {
                            outcome: ObservationsOutcome::Unsupported,
                            recv_ms: now_ms(),
                        });
                        anyhow::bail!(
                            "get_spike_observations: no reply within {} ms; \
                             not asking this agent again",
                            cfg.reply_timeout.as_millis()
                        );
                    }
                    // A bad frame also costs frame alignment. Report a redacted
                    // reason to the panel, then drop the connection.
                    Err(e) => {
                        let reason = redact(error_text(&e), cfg.token.as_deref());
                        emit(Event::SpikeObservations {
                            outcome: ObservationsOutcome::Failed(reason),
                            recv_ms: now_ms(),
                        });
                        return Err(e);
                    }
                }
            }
        }
        n = n.wrapping_add(1);
    }
}

/// Send one kill request on the live connection and await its reply with
/// the usual per-request deadline. One in flight, like every other request.
async fn kill_roundtrip(
    ws: &mut Ws,
    job: &KillJob,
    deadline: Duration,
) -> anyhow::Result<KillResult> {
    let msg = wire::format_kill_request(job.pid, job.start_time_ms, job.signal);
    request(ws, &msg, "kill", deadline, wire::decode_kill).await
}

type Ws =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

/// True when the agent reports a version older than `floor`.
///
/// Strict parse, one convention for every feature gate: only a three-part
/// `major.minor.patch` counts as a version. An absent version (`None`), a
/// two-part string, `dev`, or anything else unparsable is *unknown*, never
/// "older": a caller must not hide a feature on a version it could not
/// read, and the feature's own unavailable rendering carries the absence.
fn agent_predates(agent_version: Option<&str>, floor: (u64, u64, u64)) -> bool {
    agent_version
        .and_then(parse_agent_version)
        .is_some_and(|v| v < floor)
}

/// Parse a strict three-part `major.minor.patch` agent version (optional
/// leading `v`, `-pre`/`+build` suffixes ignored). Anything else — absent,
/// two-part, `dev` — is unreadable and returns `None`.
fn parse_agent_version(agent_version: &str) -> Option<(u64, u64, u64)> {
    let core = agent_version
        .trim()
        .trim_start_matches('v')
        .split(['-', '+'])
        .next()
        .unwrap_or("");
    let parts: Vec<u64> = core
        .split('.')
        .map(str::parse)
        .collect::<Result<_, _>>()
        .ok()?;
    if parts.len() != 3 {
        return None;
    }
    Some((parts[0], parts[1], parts[2]))
}

/// True only when the agent reports a *readable* version at or after `floor`.
/// Unlike [`agent_predates`], an absent or unreadable version is not enough:
/// callers clearing a legacy state (see `history`) must keep it until a
/// current agent proves itself.
pub(crate) fn agent_version_is_at_least(
    agent_version: Option<&str>,
    floor: (u64, u64, u64),
) -> bool {
    agent_version
        .and_then(parse_agent_version)
        .is_some_and(|v| v >= floor)
}

/// True when the agent reports a version older than 0.4.1, the first agent
/// that answers `get_container_labels`. An absent or unreadable version
/// (`dev`, a custom build) is not treated as old: the session asks once and
/// [`request_or_silence`] stops it if nothing answers.
pub fn agent_lacks_container_labels(agent_version: Option<&str>) -> bool {
    agent_predates(agent_version, (0, 4, 1))
}

/// True when the agent reports a version older than 0.5.0, the first agent
/// that serves the per-process IO rate fields (`Process` 9/10).
///
/// The GUI hides both IO columns for such an agent: the fields do not exist
/// on its wire, so the columns would be a permanent em dash. An absent or
/// unreadable version is unknown, not old (see [`agent_predates`]), and then
/// the columns stay: a row without a rate renders the unavailable em dash,
/// which is also exactly what a pre-IO agent's rows decode to, so the
/// unknown case degrades in the honest direction rather than dropping a
/// column that a current agent populates.
pub fn agent_lacks_io_rates(agent_version: Option<&str>) -> bool {
    agent_predates(agent_version, (0, 5, 0))
}

/// First agent version serving per-process GPU samples (`Process` field 11).
pub const GPU_PROC_SINCE: (u64, u64, u64) = (0, 6, 0);

/// True when the agent reports a version older than 0.6.0, the first agent
/// that serves per-process GPU samples. Mirrors `agent_lacks_io_rates`:
/// an absent or unreadable version is unknown, not old.
pub fn agent_lacks_gpu_procs(agent_version: Option<&str>) -> bool {
    agent_predates(agent_version, GPU_PROC_SINCE)
}

/// True when the agent reports a version older than 0.5.4, the first release
/// that answers `get_spike_observations`.
///
/// The 0.5.3 release predates the query; an agent that does not know the text
/// stays silent, which would otherwise desynchronise the next reply. An absent
/// or unreadable version is *unknown*, not old (see [`agent_predates`]): the
/// session asks once and [`request_or_silence`] stops it on silence.
pub fn agent_lacks_spike_observations(agent_version: Option<&str>) -> bool {
    agent_predates(agent_version, (0, 5, 4))
}

/// Like [`request`], but a missing reply within the deadline is `Ok(None)`
/// instead of an error, so the caller can record that the agent does not
/// answer this optional call before it drops the connection. A closed
/// connection or a bad frame is still an error.
async fn request_or_silence<T>(
    ws: &mut Ws,
    send: &str,
    label: &str,
    deadline: Duration,
    decode: impl Fn(Frame<'_>) -> anyhow::Result<T>,
) -> anyhow::Result<Option<T>> {
    ws.send(Message::text(send)).await?;
    match timeout(deadline, read_reply(ws, decode)).await {
        Err(_) => Ok(None),
        Ok(r) => r.map(Some).map_err(|e| e.context(label.to_string())),
    }
}

async fn request<T>(
    ws: &mut Ws,
    send: &str,
    label: &str,
    deadline: Duration,
    decode: impl Fn(Frame<'_>) -> anyhow::Result<T>,
) -> anyhow::Result<T> {
    ws.send(Message::text(send)).await?;
    timeout(deadline, read_reply(ws, decode))
        .await
        .map_err(|_| anyhow::anyhow!("{label}: no reply within {} ms", deadline.as_millis()))?
        .map_err(|e| e.context(label.to_string()))
}

/// Read the next data frame on the connection and decode it.
async fn read_reply<T>(
    ws: &mut Ws,
    decode: impl Fn(Frame<'_>) -> anyhow::Result<T>,
) -> anyhow::Result<T> {
    loop {
        match ws.next().await {
            None => anyhow::bail!("{}", CLOSED_BEFORE_REPLY),
            Some(Err(e)) => return Err(e.into()),
            Some(Ok(Message::Text(t))) => return decode(Frame::Text(t.as_str())),
            Some(Ok(Message::Binary(b))) => return decode(Frame::Binary(&b)),
            Some(Ok(Message::Close(_))) => {
                anyhow::bail!("{}", CLOSED_BEFORE_REPLY)
            }
            Some(Ok(_)) => continue, // ping/pong/frame
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wire::KillSignal;

    /// The guidance strings in `ebbtop-gui` tell the reader that `wss://` cannot
    /// be monitored and that the monitoring socket carries no TLS. That is only
    /// true because this crate builds `tokio-tungstenite` with its default
    /// `connect`/`handshake` features and no TLS backend. Pin the *behaviour*
    /// rather than the manifest text: against a socket that really accepts, a
    /// `wss://` handshake must fail at the TLS upgrade with
    /// `TlsFeatureNotEnabled`. If a TLS feature is ever added, this fails and the
    /// guidance has to be rewritten with it — which is the point: the UI claim
    /// and the build cannot drift apart.
    ///
    /// The listener matters: tungstenite dials TCP *before* it upgrades to TLS,
    /// so pointing at a closed port (`127.0.0.1:1`) fails with
    /// `ConnectionRefused` and never reaches the check this test is about. A
    /// bound-but-silent listener makes the TLS step the first thing that can
    /// fail, which is the case a real `wss://` address hits.
    #[test]
    fn wss_is_not_supported_by_this_build() {
        use tokio_tungstenite::tungstenite::Error;
        use tokio_tungstenite::tungstenite::error::UrlError;

        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        let listener = rt
            .block_on(tokio::net::TcpListener::bind("127.0.0.1:0"))
            .expect("bind a local port");
        let port = listener.local_addr().expect("local addr").port();
        // The kernel completes the TCP handshake from the listen backlog, so no
        // accept() is needed; the listener just has to stay bound.
        // `connect_async` is what `probe_once` and the poll loop call, so this is
        // the real path, not a stand-in.
        let err = rt
            .block_on(async {
                tokio_tungstenite::connect_async(format!("wss://127.0.0.1:{port}/ws")).await
            })
            .expect_err("wss:// must not connect in a build with no TLS feature");
        match err {
            Error::Url(UrlError::TlsFeatureNotEnabled) => {}
            other => panic!("expected TlsFeatureNotEnabled, got {other:?}"),
        }
        drop(listener);
    }

    #[test]
    fn token_is_not_carried_in_connect_url() {
        // Tier A: the URL never carries the token, whatever the caller passes.
        let u = connect_url("ws://h:1/ws", Some("a b&c")).unwrap();
        assert_eq!(u.as_str(), "ws://h:1/ws");
        assert_eq!(
            connect_url("ws://h:1/ws", None).unwrap().as_str(),
            "ws://h:1/ws"
        );
        assert!(connect_url("http://h/ws", None).is_err());
    }

    #[test]
    fn connect_url_strips_a_pasted_query_token() {
        // A pasted `?token=` in the base must not reintroduce the query
        // carrier (and must not trip the agent's conflict rule); other
        // query pairs are preserved.
        let u = connect_url("ws://h:1/ws?token=old-secret&x=1", Some("old-secret")).unwrap();
        assert_eq!(u.as_str(), "ws://h:1/ws?x=1");
        assert!(!u.as_str().contains("old-secret"));
        let u = connect_url("ws://h:1/ws?token=only", None).unwrap();
        assert_eq!(u.as_str(), "ws://h:1/ws");
    }

    #[test]
    fn connect_request_carries_the_token_in_the_header_not_the_url() {
        let req = connect_request("ws://h:1/ws", Some("a b&c")).unwrap();
        assert_eq!(req.uri().to_string(), "ws://h:1/ws");
        assert!(!req.uri().to_string().contains("a+b%26c"));
        assert_eq!(
            req.headers().get(header::AUTHORIZATION).unwrap(),
            "Bearer a b&c"
        );

        for token in [None, Some("")] {
            let req = connect_request("ws://h:1/ws", token).unwrap();
            assert_eq!(req.uri().to_string(), "ws://h:1/ws");
            assert!(req.headers().get(header::AUTHORIZATION).is_none());
        }

        // A pasted query token is stripped even when a header token is sent.
        let req = connect_request("ws://h:1/ws?token=pasted", Some("header-tok")).unwrap();
        assert_eq!(req.uri().to_string(), "ws://h:1/ws");
        assert_eq!(
            req.headers().get(header::AUTHORIZATION).unwrap(),
            "Bearer header-tok"
        );
    }

    #[test]
    fn legacy_carrier_puts_the_token_in_the_query_and_header_carrier_never_does() {
        assert_eq!(TokenCarrier::Header.tag(), "header");
        assert_eq!(TokenCarrier::LegacyQuery.tag(), "legacy-query");
        assert!(!TokenCarrier::Header.is_legacy());
        assert!(TokenCarrier::LegacyQuery.is_legacy());

        // Legacy: `?token=` on the normalized URL, no Authorization header,
        // and a pasted query token is replaced rather than kept.
        let req = connect_request_with_carrier(
            "ws://h:1/ws?token=pasted&x=1",
            Some("a b&c"),
            TokenCarrier::LegacyQuery,
        )
        .unwrap();
        assert!(
            req.uri().to_string().contains("token="),
            "legacy request must carry ?token=: {}",
            req.uri()
        );
        assert!(!req.uri().to_string().contains("pasted"));
        assert!(req.uri().to_string().contains("x=1"));
        assert!(
            req.headers().get(header::AUTHORIZATION).is_none(),
            "legacy request must not also send the header carrier"
        );

        // Header: never a query token, exactly the old behaviour.
        let req =
            connect_request_with_carrier("ws://h:1/ws", Some("header-tok"), TokenCarrier::Header)
                .unwrap();
        assert!(!req.uri().to_string().contains("?token="));
        assert!(!req.uri().to_string().contains("token="));
        assert_eq!(
            req.headers().get(header::AUTHORIZATION).unwrap(),
            "Bearer header-tok"
        );

        // Tokenless uses neither carrier, whichever was asked for.
        for carrier in [TokenCarrier::Header, TokenCarrier::LegacyQuery] {
            for token in [None, Some("")] {
                let req = connect_request_with_carrier("ws://h:1/ws", token, carrier).unwrap();
                assert_eq!(req.uri().to_string(), "ws://h:1/ws");
                assert!(req.headers().get(header::AUTHORIZATION).is_none());
            }
        }
    }

    #[test]
    fn normalize_bare_host_gets_defaults() {
        assert_eq!(
            normalize_base_url("myserver").unwrap(),
            "ws://myserver:45976/ws"
        );
        assert_eq!(
            normalize_base_url("  192.168.1.10  ").unwrap(),
            "ws://192.168.1.10:45976/ws"
        );
    }

    #[test]
    fn normalize_keeps_explicit_parts() {
        assert_eq!(
            normalize_base_url("192.168.1.10:1234").unwrap(),
            "ws://192.168.1.10:1234/ws"
        );
        assert_eq!(
            normalize_base_url("wss://h:1/custom").unwrap(),
            "wss://h:1/custom"
        );
        assert_eq!(normalize_base_url("ws://h/ws").unwrap(), "ws://h:45976/ws");
        assert!(normalize_base_url("http://h/ws").is_err());
        assert!(normalize_base_url("   ").is_err());
    }

    #[test]
    fn connect_url_accepts_bare_host() {
        let u = connect_url("myserver", Some("t")).unwrap();
        assert_eq!(u.as_str(), "ws://myserver:45976/ws");
    }

    #[test]
    fn token_clean_and_warning() {
        assert_eq!(clean_token("  abc\n"), "abc");
        assert_eq!(clean_token("a b c"), "abc");
        let good = "a".repeat(64);
        assert!(token_warning(&good).is_none());
        assert!(token_warning("short").is_some());
        assert!(token_warning("").is_none());
    }

    #[test]
    fn redact_hides_token() {
        assert_eq!(
            redact("bad ws://h/?token=s3cr3t".into(), Some("s3cr3t")),
            "bad ws://h/?token=<token>"
        );
    }

    #[test]
    fn backoff_doubles_and_caps() {
        let (a, b) = (Duration::from_millis(500), Duration::from_secs(10));
        let mut d = Duration::ZERO;
        let seq: Vec<u128> = (0..7)
            .map(|_| {
                d = next_backoff(d, a, b);
                d.as_millis()
            })
            .collect();
        assert_eq!(seq, vec![500, 1000, 2000, 4000, 8000, 10000, 10000]);
        assert_eq!(
            ClientConfig::new("ws://h/ws", None).backoff_max,
            Duration::from_secs(4)
        );
    }

    #[test]
    fn error_text_drops_repeated_source() {
        let io = std::io::Error::new(
            std::io::ErrorKind::ConnectionRefused,
            "Connection refused (os error 111)",
        );
        let e = anyhow::Error::new(io)
            .context("IO error: Connection refused (os error 111)")
            .context("get_metrics");
        assert_eq!(
            error_text(&e),
            "get_metrics: IO error: Connection refused (os error 111)"
        );
    }

    // ---- Scope-aware session: a read-only credential asks for nothing ------

    #[derive(Default)]
    struct AgentSaw {
        metrics: u32,
        detail: Vec<String>,
        kill: Vec<String>,
        labels: u32,
        observations: u32,
        connections: u32,
    }

    /// How the fake agent treats the spike-observations call.
    #[derive(Clone, Copy, PartialEq)]
    enum ObsAnswer {
        Data,
        Silent,
        Refuse,
    }

    const SPIKE_REPLY: &str = r#"{
      "schema":"ebbtop.spike_observations/1",
      "agent_version":"0.5.4",
      "recording":"on",
      "boot_id":"boot-1",
      "bounds":{"max_span_ms":3600000,"max_bytes":16777216},
      "coverage":{"first_ts_ms":1000,"last_ts_ms":3000,"ticks":3,"gaps":[[1000,3000]]},
      "identities":[
        {"boot_id":"boot-1","pid":4000,"start_ticks":11,"comm":"burner",
         "workload":"host","first_ts_ms":1000,"last_ts_ms":3000,"samples":3,
         "peak_delta_ticks":600,"peak_elapsed_ms":1000,
         "rss_kb_first":10,"rss_kb_last":12}
      ],
      "records":[
        {"ts_ms":1000,"boot_id":"boot-1","pid":4000,"start_ticks":11,
         "comm":"burner","workload":"host","cpu_ticks":100,"rss_kb":10}
      ],
      "records_total":3,
      "records_truncated":false,
      "records_unreadable":0
    }"#;

    /// A fake agent on loopback. `refuse_detail` makes it answer every detail
    /// request with the read-only refusal (the shape the real agent sends).
    async fn fake_agent(
        refuse_detail: bool,
    ) -> (
        std::net::SocketAddr,
        std::sync::Arc<std::sync::Mutex<AgentSaw>>,
    ) {
        fake_agent_with(refuse_detail, true, None, 0, ObsAnswer::Data).await
    }

    /// `answer_labels: false` is a pre-0.4.1 agent: it ignores
    /// `get_container_labels` and never replies. `agent_version` is what its
    /// metrics frame reports (None = the field is absent). `observations`
    /// selects data, silence or a scope refusal for the #137 call.
    async fn fake_agent_with(
        refuse_detail: bool,
        answer_labels: bool,
        agent_version: Option<&'static str>,
        labels_delay_ms: u64,
        observations: ObsAnswer,
    ) -> (
        std::net::SocketAddr,
        std::sync::Arc<std::sync::Mutex<AgentSaw>>,
    ) {
        use prost::Message as _;
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        let saw = std::sync::Arc::new(std::sync::Mutex::new(AgentSaw::default()));
        let seen = saw.clone();
        tokio::spawn(async move {
            loop {
                let Ok((stream, _)) = listener.accept().await else {
                    return;
                };
                seen.lock().unwrap().connections += 1;
                let Ok(mut ws) = tokio_tungstenite::accept_async(stream).await else {
                    continue;
                };
                while let Some(Ok(msg)) = ws.next().await {
                    let Some(req) = msg.to_text().ok().map(str::to_string) else {
                        continue;
                    };
                    let reply = if req == "get_metrics" {
                        seen.lock().unwrap().metrics += 1;
                        let ver = agent_version
                            .map(|v| format!(r#","agent_version":"{v}""#))
                            .unwrap_or_default();
                        Some(Message::text(format!(
                            r#"{{"sampled_at_ms":1700000000000,"cpu_total":1.0,"cpu_per_core":[1.0],
                           "mem_total":8,"mem_used":4,"swap_total":0,"swap_used":0,"hostname":"h"{ver}}}"#
                        )))
                    } else if req == "get_processes" {
                        let p = Processes {
                            process_count: 0,
                            rows: Vec::new(),
                            sampled_at_ms: 1700000000000,
                        };
                        let mut buf = Vec::new();
                        p.encode(&mut buf).expect("encode");
                        Some(Message::binary(buf))
                    } else if req.starts_with("get_process_metrics:") {
                        seen.lock().unwrap().detail.push(req.clone());
                        Some(if refuse_detail {
                            Message::text(r#"{"error":"read-only token scope","request":"detail"}"#)
                        } else {
                            Message::text(
                                r#"{"error":"Process 4242 not found","request":"detail"}"#,
                            )
                        })
                    } else if req.starts_with("kill:") {
                        seen.lock().unwrap().kill.push(req.clone());
                        Some(Message::text(
                            r#"{"ok":false,"pid":4242,"signal":"TERM","error":"read-only token scope"}"#,
                        ))
                    } else if req == "get_disks" {
                        Some(Message::text("[]"))
                    } else if req == "get_container_labels" {
                        seen.lock().unwrap().labels += 1;
                        if labels_delay_ms > 0 {
                            tokio::time::sleep(Duration::from_millis(labels_delay_ms)).await;
                        }
                        answer_labels
                            .then(|| Message::text(r#"{"labels":{},"cached_at":1,"source":""}"#))
                    } else if req == crate::wire::encode_spike_observations_request() {
                        seen.lock().unwrap().observations += 1;
                        match observations {
                            ObsAnswer::Data => Some(Message::text(SPIKE_REPLY)),
                            ObsAnswer::Refuse => Some(Message::text(
                                r#"{"error":"read-only token scope","request":"observations"}"#,
                            )),
                            ObsAnswer::Silent => None,
                        }
                    } else {
                        None
                    };
                    if let Some(r) = reply {
                        let _ = futures_util::SinkExt::send(&mut ws, r).await;
                    }
                }
            }
        });
        (addr, saw)
    }

    struct Seen {
        events: Vec<String>,
    }

    fn record(seen: &mut Seen, ev: &Event) {
        seen.events.push(match ev {
            Event::Metrics { .. } => "metrics".into(),
            Event::Processes { .. } => "processes".into(),
            Event::ProcessDetail { .. } => "detail".into(),
            Event::KillResult { r, .. } => {
                format!("kill:{}", r.error.as_deref().unwrap_or("ok"))
            }
            Event::ReadOnlySession => "readonly".into(),
            Event::LegacyCarrier => "legacy-carrier".into(),
            Event::Disconnected { .. } => "down".into(),
            Event::Connecting { .. } => "connecting".into(),
            Event::Connected => "connected".into(),
            Event::Disks { .. } => "disks".into(),
            Event::ContainerLabels { .. } => "labels".into(),
            Event::SpikeObservations { outcome, .. } => match outcome {
                ObservationsOutcome::Data(_) => "observations".into(),
                ObservationsOutcome::Refused(_) => "observations:refused".into(),
                ObservationsOutcome::Unsupported => "observations:unsupported".into(),
                ObservationsOutcome::Failed(_) => "observations:failed".into(),
            },
        });
    }

    async fn wait_for(pred: impl Fn() -> bool) {
        for _ in 0..200 {
            if pred() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("condition never became true");
    }

    /// Issue #106: the IO rate fields shipped in 0.5.0, so a 0.4.4 agent gets
    /// no IO columns and a 0.5.0 one does. Same strict parse as the labels
    /// gate: unknown is not old, so an unreadable version keeps the columns
    /// and the rows then render the unavailable em dash.
    #[test]
    fn io_rate_fields_need_an_0_5_0_agent() {
        assert!(agent_lacks_io_rates(Some("0.4.4")));
        assert!(agent_lacks_io_rates(Some("v0.4.4")));
        assert!(agent_lacks_io_rates(Some("0.4.4-rc1")));
        assert!(agent_lacks_io_rates(Some("0.4.0")));
        assert!(agent_lacks_io_rates(Some("0.2.9")));
        assert!(!agent_lacks_io_rates(Some("0.5.0")));
        assert!(!agent_lacks_io_rates(Some("0.5.0+build.7")));
        assert!(!agent_lacks_io_rates(Some("0.5.2")));
        assert!(!agent_lacks_io_rates(Some("1.0.0")));
        // Unknown is not old: the columns stay and the em dash carries it.
        for v in [None, Some(""), Some("dev"), Some("0.5"), Some("1.2.x")] {
            assert!(!agent_lacks_io_rates(v), "{v:?}");
        }
    }

    #[test]
    fn gpu_procs_need_an_0_6_0_agent() {
        assert_eq!(GPU_PROC_SINCE, (0, 6, 0));
        assert!(agent_lacks_gpu_procs(Some("0.5.3")));
        assert!(agent_lacks_gpu_procs(Some("v0.5.3")));
        assert!(agent_lacks_gpu_procs(Some("0.5.9")));
        assert!(agent_lacks_gpu_procs(Some("0.4.4")));
        assert!(!agent_lacks_gpu_procs(Some("0.6.0")));
        assert!(!agent_lacks_gpu_procs(Some("0.6.0+build.7")));
        assert!(!agent_lacks_gpu_procs(Some("1.0.0")));
        // Unknown is not old.
        for v in [None, Some(""), Some("dev"), Some("0.5"), Some("1.2.x")] {
            assert!(!agent_lacks_gpu_procs(v), "{v:?}");
        }
    }

    #[test]
    fn container_labels_need_an_0_4_1_agent() {
        assert!(agent_lacks_container_labels(Some("0.4.0")));
        assert!(agent_lacks_container_labels(Some("v0.3.4")));
        assert!(agent_lacks_container_labels(Some("0.2.9")));
        assert!(!agent_lacks_container_labels(Some("0.4.1")));
        assert!(!agent_lacks_container_labels(Some("0.4.1-rc1")));
        assert!(!agent_lacks_container_labels(Some("0.5.0")));
        assert!(!agent_lacks_container_labels(Some("1.0.0+build.7")));
        // Unknown is not old: the session asks once and stops on silence.
        for v in [None, Some(""), Some("dev"), Some("0.4"), Some("1.2.x")] {
            assert!(!agent_lacks_container_labels(v), "{v:?}");
        }
    }

    /// A 0.4.0 agent reports its version and never answers the labels call:
    /// the 0.4.1 client must not ask it, and must stay on one connection.
    #[tokio::test]
    async fn an_0_4_0_agent_is_never_asked_for_container_labels() {
        let (addr, saw) = fake_agent_with(false, false, Some("0.4.0"), 0, ObsAnswer::Data).await;
        let mut cfg = ClientConfig::new(format!("ws://{addr}/ws"), Some("t".into()));
        cfg.tick = Duration::from_millis(10);
        cfg.reply_timeout = Duration::from_millis(300);
        let task = tokio::spawn(run_with_kill(cfg, None, |_| {}));
        let count = saw.clone();
        // 70 ticks: past the 30-tick labels cadence twice.
        wait_for(|| count.lock().unwrap().metrics >= 70).await;
        task.abort();
        let agent = saw.lock().unwrap();
        assert_eq!(
            agent.labels, 0,
            "an 0.4.0 agent must not be asked for labels"
        );
        assert_eq!(agent.connections, 1, "the session must not reconnect");
    }

    /// An agent with no readable version that ignores the call (an old build
    /// without the field): asked once, one reconnect, then never asked again.
    #[tokio::test]
    async fn a_silent_agent_is_asked_for_labels_once_and_then_left_alone() {
        let (addr, saw) = fake_agent_with(false, false, None, 0, ObsAnswer::Data).await;
        let mut cfg = ClientConfig::new(format!("ws://{addr}/ws"), Some("t".into()));
        cfg.tick = Duration::from_millis(10);
        cfg.reply_timeout = Duration::from_millis(300);
        cfg.backoff_min = Duration::from_millis(10);
        let task = tokio::spawn(run_with_kill(cfg, None, |_| {}));
        let count = saw.clone();
        wait_for(|| count.lock().unwrap().metrics >= 70).await;
        task.abort();
        let agent = saw.lock().unwrap();
        assert_eq!(agent.labels, 1, "one unanswered try, then never again");
        assert!(
            agent.connections <= 2,
            "at most one reconnect: saw {}",
            agent.connections
        );
    }

    /// A 0.4.1 agent that answers the labels call after the deadline: the late
    /// frame must never be read as the next request's reply. One reconnect,
    /// then the client stops asking, and metrics keep flowing.
    #[tokio::test]
    async fn a_late_labels_reply_is_never_read_as_the_next_reply() {
        use tokio::sync::mpsc::unbounded_channel;
        let (addr, saw) = fake_agent_with(false, true, Some("0.4.1"), 400, ObsAnswer::Data).await;
        let mut cfg = ClientConfig::new(
            format!("ws://{addr}/ws"),
            Some("late-reply-test-token".into()),
        );
        cfg.tick = Duration::from_millis(10);
        cfg.reply_timeout = Duration::from_millis(300);
        cfg.backoff_min = Duration::from_millis(10);
        let (tx, mut rx) = unbounded_channel::<String>();
        let task = tokio::spawn(run_with_kill(cfg, None, move |ev| {
            if let Event::Disconnected { reason, .. } = ev {
                let _ = tx.send(reason);
            }
        }));
        let count = saw.clone();
        wait_for(|| count.lock().unwrap().metrics >= 70).await;
        task.abort();
        let mut reasons = Vec::new();
        while let Ok(r) = rx.try_recv() {
            reasons.push(r);
        }
        assert!(
            reasons.iter().all(|r| r.contains("get_container_labels")),
            "a late labels frame was misread as another reply: {reasons:?}"
        );
        assert!(reasons.len() <= 1, "at most one reconnect: {reasons:?}");
        assert_eq!(
            saw.lock().unwrap().labels,
            1,
            "asked once, then never again"
        );
    }

    /// An 0.4.1 agent answers, so labels keep flowing every 30 ticks.
    #[tokio::test]
    async fn an_0_4_1_agent_is_asked_for_labels_on_the_cadence() {
        let (addr, saw) = fake_agent_with(false, true, Some("0.4.1"), 0, ObsAnswer::Data).await;
        let mut cfg = ClientConfig::new(format!("ws://{addr}/ws"), Some("t".into()));
        cfg.tick = Duration::from_millis(10);
        cfg.reply_timeout = Duration::from_millis(300);
        let task = tokio::spawn(run_with_kill(cfg, None, |_| {}));
        let count = saw.clone();
        wait_for(|| count.lock().unwrap().metrics >= 70).await;
        task.abort();
        let agent = saw.lock().unwrap();
        assert!(agent.labels >= 3, "ticks 0, 30, 60: saw {}", agent.labels);
        assert_eq!(agent.connections, 1);
    }

    // ---- Spike observations (#137) --------------------------------------

    #[test]
    fn spike_observations_need_an_0_5_4_agent() {
        assert!(agent_lacks_spike_observations(Some("0.5.3")));
        assert!(agent_lacks_spike_observations(Some("v0.5.3")));
        assert!(agent_lacks_spike_observations(Some("0.5.3-rc1")));
        assert!(agent_lacks_spike_observations(Some("0.4.4")));
        assert!(!agent_lacks_spike_observations(Some("0.5.4")));
        assert!(!agent_lacks_spike_observations(Some("0.6.0")));
        assert!(!agent_lacks_spike_observations(Some("1.0.0+build.7")));
        // Unknown is not old: ask once, then silence stops it.
        for v in [None, Some(""), Some("dev"), Some("0.5"), Some("1.2.x")] {
            assert!(!agent_lacks_spike_observations(v), "{v:?}");
        }
    }

    /// A 0.5.3 agent predates the call: the request answers `Unsupported`
    /// locally and the literal never reaches the wire.
    #[tokio::test]
    async fn a_0_5_3_agent_is_never_asked_for_observations() {
        let (addr, saw) = fake_agent_with(false, true, Some("0.5.3"), 0, ObsAnswer::Data).await;
        let mut cfg = ClientConfig::new(format!("ws://{addr}/ws"), Some("t".into()));
        cfg.tick = Duration::from_millis(10);
        cfg.reply_timeout = Duration::from_millis(300);
        cfg.request_spike_observations();
        let seen = std::sync::Arc::new(std::sync::Mutex::new(Seen { events: Vec::new() }));
        let sink = seen.clone();
        let task = tokio::spawn(run_with_kill(cfg, None, move |ev| {
            let mut s = sink.lock().unwrap();
            record(&mut s, &ev);
        }));
        let count = saw.clone();
        wait_for(|| count.lock().unwrap().metrics >= 4).await;
        task.abort();
        assert_eq!(
            saw.lock().unwrap().observations,
            0,
            "a pre-0.5.4 agent must not be asked"
        );
        let events = &seen.lock().unwrap().events;
        assert!(
            events.iter().any(|e| e == "observations:unsupported"),
            "{events:?}"
        );
        assert!(
            !events.iter().any(|e| e == "observations"),
            "no data event for an old agent: {events:?}"
        );
    }

    /// An unreadable version that ignores the call is asked exactly once;
    /// the client reconnects once and never asks that agent again.
    #[tokio::test]
    async fn a_silent_agent_is_asked_for_observations_once() {
        let (addr, saw) = fake_agent_with(false, true, None, 0, ObsAnswer::Silent).await;
        let mut cfg = ClientConfig::new(format!("ws://{addr}/ws"), Some("t".into()));
        cfg.tick = Duration::from_millis(10);
        cfg.reply_timeout = Duration::from_millis(200);
        cfg.backoff_min = Duration::from_millis(10);
        cfg.request_spike_observations();
        let seen = std::sync::Arc::new(std::sync::Mutex::new(Seen { events: Vec::new() }));
        let sink = seen.clone();
        let task = tokio::spawn(run_with_kill(cfg, None, move |ev| {
            let mut s = sink.lock().unwrap();
            record(&mut s, &ev);
        }));
        let count = saw.clone();
        wait_for(|| count.lock().unwrap().metrics >= 20).await;
        task.abort();
        let agent = saw.lock().unwrap();
        assert_eq!(
            agent.observations, 1,
            "one unanswered try, then never again"
        );
        assert!(
            agent.connections <= 2,
            "at most one reconnect: saw {}",
            agent.connections
        );
        let events = &seen.lock().unwrap().events;
        assert!(
            events.iter().any(|e| e == "observations:unsupported"),
            "{events:?}"
        );
    }

    /// A supporting agent answers with typed data, once per request.
    #[tokio::test]
    async fn a_0_5_4_agent_answers_observations_with_typed_data() {
        let (addr, saw) = fake_agent_with(false, true, Some("0.5.4"), 0, ObsAnswer::Data).await;
        let mut cfg = ClientConfig::new(format!("ws://{addr}/ws"), Some("t".into()));
        cfg.tick = Duration::from_millis(10);
        cfg.reply_timeout = Duration::from_millis(300);
        cfg.request_spike_observations();
        let got = std::sync::Arc::new(std::sync::Mutex::new(None));
        let sink = got.clone();
        let task = tokio::spawn(run_with_kill(cfg, None, move |ev| {
            if let Event::SpikeObservations { outcome, .. } = ev {
                *sink.lock().unwrap() = Some(outcome);
            }
        }));
        let count = saw.clone();
        wait_for(|| count.lock().unwrap().observations >= 1).await;
        wait_for(|| got.lock().unwrap().is_some()).await;
        task.abort();
        let outcome = got.lock().unwrap().take().unwrap();
        let ObservationsOutcome::Data(d) = outcome else {
            panic!("expected data, got {outcome:?}");
        };
        assert_eq!(d.identities[0].comm, "burner");
        assert_eq!(d.identities[0].peak_delta_ticks, Some(600));
        assert_eq!(d.coverage.gaps, vec![[1000, 3000]]);
        // One click is one request, not a poll.
        tokio::time::sleep(Duration::from_millis(80)).await;
        assert_eq!(saw.lock().unwrap().observations, 1);
    }

    /// A stored read-only scope answers locally: the observations literal is
    /// never sent, and the panel gets the refusal state.
    #[tokio::test]
    async fn a_read_only_scope_never_sends_for_observations() {
        let (addr, saw) = fake_agent(true).await;
        let mut cfg = ClientConfig::new(format!("ws://{addr}/ws"), Some("t".into()));
        cfg.scope = Scope::ReadOnly;
        cfg.tick = Duration::from_millis(10);
        cfg.reply_timeout = Duration::from_millis(300);
        cfg.request_spike_observations();
        let seen = std::sync::Arc::new(std::sync::Mutex::new(Seen { events: Vec::new() }));
        let sink = seen.clone();
        let task = tokio::spawn(run_with_kill(cfg, None, move |ev| {
            let mut s = sink.lock().unwrap();
            record(&mut s, &ev);
        }));
        let count = saw.clone();
        wait_for(|| count.lock().unwrap().metrics >= 4).await;
        task.abort();
        assert_eq!(
            saw.lock().unwrap().observations,
            0,
            "a read-only scope must never put observations on the wire"
        );
        let events = &seen.lock().unwrap().events;
        assert!(
            events.iter().any(|e| e == "observations:refused"),
            "{events:?}"
        );
    }

    /// An old config that believed it had the full protocol learns from one
    /// refusal: the session is downgraded and the next click asks locally.
    #[tokio::test]
    async fn a_refused_observations_query_marks_the_session_read_only() {
        let (addr, saw) = fake_agent_with(false, true, Some("0.5.4"), 0, ObsAnswer::Refuse).await;
        let mut cfg = ClientConfig::new(format!("ws://{addr}/ws"), Some("t".into()));
        cfg.tick = Duration::from_millis(10);
        cfg.reply_timeout = Duration::from_millis(300);
        cfg.request_spike_observations();
        let ro = cfg.session_read_only.clone();
        let seen = std::sync::Arc::new(std::sync::Mutex::new(Seen { events: Vec::new() }));
        let sink = seen.clone();
        let task = tokio::spawn(run_with_kill(cfg, None, move |ev| {
            let mut s = sink.lock().unwrap();
            record(&mut s, &ev);
        }));
        wait_for(|| ro.load(Ordering::Relaxed)).await;
        task.abort();
        assert_eq!(saw.lock().unwrap().observations, 1);
        let events = &seen.lock().unwrap().events;
        assert_eq!(
            events.iter().filter(|e| *e == "readonly").count(),
            1,
            "one session downgrade: {events:?}"
        );
        assert!(
            events.iter().any(|e| e == "observations:refused"),
            "{events:?}"
        );
    }

    /// A failed decode reports a redacted reason, never the token or URL.
    #[tokio::test]
    async fn a_failed_observations_query_never_leaks_the_token() {
        use prost::Message as _;
        use tokio::net::TcpListener;
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let Ok((stream, _)) = listener.accept().await else {
                return;
            };
            let Ok(mut ws) = tokio_tungstenite::accept_async(stream).await else {
                return;
            };
            while let Some(Ok(msg)) = ws.next().await {
                let Some(req) = msg.to_text().ok() else {
                    continue;
                };
                let reply = if req == "get_metrics" {
                    Message::text(
                        r#"{"sampled_at_ms":1,"cpu_total":1.0,"cpu_per_core":[1.0],
                           "mem_total":8,"mem_used":4,"swap_total":0,"swap_used":0,
                           "hostname":"h","agent_version":"0.5.4"}"#,
                    )
                } else if req == "get_processes" {
                    let p = Processes {
                        process_count: 0,
                        rows: Vec::new(),
                        sampled_at_ms: 1,
                    };
                    let mut buf = Vec::new();
                    p.encode(&mut buf).unwrap();
                    Message::binary(buf)
                } else if req == "get_disks" {
                    Message::text("[]")
                } else if req == "get_container_labels" {
                    Message::text(r#"{"labels":{},"cached_at":1,"source":""}"#)
                } else if req == crate::wire::encode_spike_observations_request() {
                    Message::text(r#"{"schema":42}"#)
                } else {
                    continue;
                };
                let _ = futures_util::SinkExt::send(&mut ws, reply).await;
            }
        });
        let token = "s3cr3t-token-value";
        let mut cfg = ClientConfig::new(format!("ws://{addr}/ws"), Some(token.into()));
        cfg.tick = Duration::from_millis(10);
        cfg.reply_timeout = Duration::from_millis(300);
        cfg.request_spike_observations();
        let got = std::sync::Arc::new(std::sync::Mutex::new(None));
        let sink = got.clone();
        let task = tokio::spawn(run_with_kill(cfg, None, move |ev| {
            if let Event::SpikeObservations { outcome, .. } = ev {
                *sink.lock().unwrap() = Some(outcome);
            }
        }));
        wait_for(|| got.lock().unwrap().is_some()).await;
        task.abort();
        let outcome = got.lock().unwrap().take().unwrap();
        let ObservationsOutcome::Failed(reason) = outcome else {
            panic!("expected failed, got {outcome:?}");
        };
        assert!(!reason.contains(token), "token leaked: {reason}");
        assert!(!reason.contains("ws://"), "URL leaked: {reason}");
    }

    #[tokio::test]
    async fn a_stored_read_only_scope_never_asks_for_detail_or_kill() {
        use tokio::sync::mpsc::unbounded_channel;
        let (addr, saw) = fake_agent(true).await;
        let mut cfg = ClientConfig::new(format!("ws://{addr}/ws"), Some("t".into()));
        cfg.scope = Scope::ReadOnly;
        cfg.tick = Duration::from_millis(25);
        cfg.reply_timeout = Duration::from_millis(500);
        cfg.detail_pid.store(4242, Ordering::Relaxed);
        let ro = cfg.session_read_only.clone();
        let (ktx, krx) = unbounded_channel();
        ktx.send(KillJob {
            pid: 4242,
            start_time_ms: 1,
            signal: KillSignal::Term,
        })
        .unwrap();

        let seen = std::sync::Arc::new(std::sync::Mutex::new(Seen { events: Vec::new() }));
        let sink = seen.clone();
        let task = tokio::spawn(run_with_kill(cfg, Some(krx), move |ev| {
            let mut s = sink.lock().unwrap();
            record(&mut s, &ev);
        }));

        let count = saw.clone();
        wait_for(|| count.lock().unwrap().metrics >= 4).await;
        task.abort();

        let agent = saw.lock().unwrap();
        assert_eq!(
            agent.detail.len(),
            0,
            "a read-only scope must not ask for detail: {:?}",
            agent.detail
        );
        assert!(
            agent.kill.is_empty(),
            "a read-only scope must not send kill: {:?}",
            agent.kill
        );
        let events = &seen.lock().unwrap().events;
        assert_eq!(
            events.iter().filter(|e| *e == "readonly").count(),
            1,
            "a stored scope is announced once, before the first tick: {events:?}"
        );
        assert!(
            !ro.load(Ordering::Relaxed),
            "nothing was refused, so no session downgrade was needed"
        );
        assert!(
            events
                .iter()
                .any(|e| *e == format!("kill:{}", ERR_READ_ONLY_SCOPE)),
            "the queued kill still gets an answer: {events:?}"
        );
    }

    #[tokio::test]
    async fn a_refused_detail_marks_the_session_read_only_after_one_request() {
        use tokio::sync::mpsc::unbounded_channel;
        let (addr, saw) = fake_agent(true).await;
        let mut cfg = ClientConfig::new(format!("ws://{addr}/ws"), Some("t".into()));
        // An old config: paired before scopes were stored, so it believes it
        // has the full protocol.
        cfg.tick = Duration::from_millis(25);
        cfg.reply_timeout = Duration::from_millis(500);
        cfg.detail_pid.store(4242, Ordering::Relaxed);
        let ro = cfg.session_read_only.clone();
        let (_ktx, krx) = unbounded_channel::<KillJob>();

        let seen = std::sync::Arc::new(std::sync::Mutex::new(Seen { events: Vec::new() }));
        let sink = seen.clone();
        let task = tokio::spawn(run_with_kill(cfg, Some(krx), move |ev| {
            let mut s = sink.lock().unwrap();
            record(&mut s, &ev);
        }));

        let count = saw.clone();
        wait_for(|| count.lock().unwrap().metrics >= 6).await;
        task.abort();

        assert_eq!(
            saw.lock().unwrap().detail.len(),
            1,
            "one refusal is the discovery; the loop then stops"
        );
        assert!(ro.load(Ordering::Relaxed));
        let events = &seen.lock().unwrap().events;
        assert_eq!(
            events.iter().filter(|e| *e == "readonly").count(),
            1,
            "one event per session: {events:?}"
        );
        assert!(
            !events.iter().any(|e| e == "detail"),
            "a refusal must not render as detail: {events:?}"
        );
    }

    #[test]
    fn scope_wire_values_round_trip() {
        assert_eq!(Scope::from_wire("read_only"), Scope::ReadOnly);
        assert_eq!(Scope::from_wire(""), Scope::Full);
        assert_eq!(Scope::from_wire("something-new"), Scope::Full);
        assert_eq!(Scope::ReadOnly.as_wire(), SCOPE_READ_ONLY);
        assert_eq!(Scope::Full.as_wire(), "full");
        // A config without the field keeps full scope (existing sources).
        assert_eq!(
            serde_json::from_str::<Scope>("\"full\"").unwrap(),
            Scope::Full
        );
        assert_eq!(
            serde_json::to_string(&Scope::ReadOnly).unwrap(),
            "\"read_only\""
        );
    }

    #[test]
    fn detail_refusal_is_told_apart_from_a_dead_pid() {
        let refused = crate::wire::decode_detail_reply(crate::wire::Frame::Text(
            r#"{"error":"read-only token scope","request":"detail"}"#,
        ))
        .unwrap();
        assert!(
            matches!(refused, crate::wire::DetailReply::Refused(e) if e == ERR_READ_ONLY_SCOPE)
        );
        let dead = crate::wire::decode_detail_reply(crate::wire::Frame::Text(
            r#"{"error":"Process 9 not found","request":"detail","pid":9}"#,
        ))
        .unwrap();
        assert!(matches!(dead, crate::wire::DetailReply::NotFound));
        // The legacy decoder keeps its "no detail" contract for both.
        assert!(
            crate::wire::decode_process_detail(crate::wire::Frame::Text(
                r#"{"error":"read-only token scope","request":"detail"}"#
            ))
            .unwrap()
            .is_none()
        );
    }

    #[tokio::test]
    async fn probe_refused_connection_is_an_error_without_token() {
        let r = probe_once(
            "ws://127.0.0.1:1/ws",
            Some("s3cr3t"),
            Duration::from_secs(2),
        )
        .await;
        let e = r.expect_err("closed port must fail");
        assert!(!e.contains("s3cr3t"), "probe error leaked token: {e}");
    }

    #[test]
    fn probe_hint_is_neutral_when_the_agent_closes_before_replying() {
        for err in [
            "get_metrics: agent closed the connection before replying",
            "kill: agent closed the connection (wrong token?)",
        ] {
            let h = probe_hint(err);
            assert_eq!(
                h, "closed before replying: token refused or agent too old for this client",
                "unhelpful: {h}"
            );
        }
    }

    #[test]
    fn probe_hint_keeps_unreachable_detail() {
        let h = probe_hint("connect timed out");
        assert!(h.contains("cannot reach"), "unhelpful: {h}");
        assert!(h.contains("connect timed out"), "detail lost: {h}");
    }

    #[tokio::test]
    async fn probe_returns_hostname() {
        use tokio::net::TcpListener;
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        tokio::spawn(async move {
            let (stream, _) = listener.accept().await.expect("accept");
            let mut ws = tokio_tungstenite::accept_async(stream).await.expect("ws");
            let msg = ws.next().await.expect("request").expect("msg");
            assert_eq!(msg.to_text().expect("text"), "get_metrics");
            let body = r#"{"sampled_at_ms":1700000000000,"cpu_total":1.0,"cpu_per_core":[1.0],"mem_total":8,"mem_used":4,"swap_total":0,"swap_used":0,"hostname":"fakehost"}"#;
            ws.send(Message::text(body)).await.expect("reply");
        });
        let r = probe_once(
            &format!("ws://{addr}/ws"),
            Some("s3cr3t"),
            Duration::from_secs(5),
        )
        .await;
        let ok = r.expect("probe");
        assert_eq!(ok.hostname, "fakehost");
        assert_eq!(ok.carrier, TokenCarrier::Header);
    }

    // ---- E4: actionable pairing diagnostics -------------------------------
    //
    // Every fixture server below is local (127.0.0.1, ephemeral port): no
    // test touches a real agent or the network path a user would use.

    /// Dummy secret used as the probe token. It must never come back out of
    /// a probe, a diagnosis, a log line or a support summary.
    const SENTINEL: &str = "DUMMYSENTINEL0123456789abcdef0123456789abcdef0123456789abcdef0123";

    /// A pre-0.5.3-style agent: it completes the upgrade, then answers only
    /// when the expected token arrived in the `?token=` query. Header (or
    /// wrong-query) attempts are read once and closed, like the real legacy
    /// token gate. Records the carrier of each handshake ("header",
    /// "legacy-query" or "none") without ever recording the token itself.
    /// Answers metrics/processes/disks on an accepted legacy session, so the
    /// same fixture drives `probe_once` and the full session loop.
    #[allow(clippy::result_large_err)] // accept_hdr_async mandates this Err type
    async fn query_only_agent(
        expected_token: &'static str,
    ) -> (
        std::net::SocketAddr,
        std::sync::Arc<std::sync::Mutex<Vec<&'static str>>>,
    ) {
        use prost::Message as _;
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        let saw = std::sync::Arc::new(std::sync::Mutex::new(Vec::<&'static str>::new()));
        let seen = saw.clone();
        tokio::spawn(async move {
            loop {
                let Ok((stream, _)) = listener.accept().await else {
                    return;
                };
                let seen_cb = seen.clone();
                let accepted_slot = std::sync::Arc::new(std::sync::Mutex::new(false));
                let accepted_cb = accepted_slot.clone();
                use tokio_tungstenite::tungstenite::handshake::server::{
                    ErrorResponse as ServerErrorResponse, Request as ServerRequest,
                    Response as ServerResponse,
                };
                let ws = tokio_tungstenite::accept_hdr_async(
                    stream,
                    move |req: &ServerRequest,
                          resp: ServerResponse|
                          -> Result<ServerResponse, ServerErrorResponse> {
                        let uri = req.uri().to_string();
                        let has_auth = req.headers().contains_key(header::AUTHORIZATION);
                        let legacy_ok =
                            !has_auth && uri.contains(&format!("token={expected_token}"));
                        seen_cb.lock().unwrap().push(if uri.contains("token=") {
                            "legacy-query"
                        } else if has_auth {
                            "header"
                        } else {
                            "none"
                        });
                        *accepted_cb.lock().unwrap() = legacy_ok;
                        Ok(resp)
                    },
                )
                .await;
                let Ok(mut ws) = ws else { continue };
                let accepted = *accepted_slot.lock().unwrap();
                while let Some(Ok(msg)) = ws.next().await {
                    let Some(req) = msg.to_text().ok().map(str::to_string) else {
                        continue;
                    };
                    if !accepted {
                        let _ = ws.close(None).await;
                        break;
                    }
                    let reply = if req == "get_metrics" {
                        Some(Message::text(
                            r#"{"sampled_at_ms":1700000000000,"cpu_total":1.0,"cpu_per_core":[1.0],"mem_total":8,"mem_used":4,"swap_total":0,"swap_used":0,"hostname":"legacyhost","agent_version":"0.4.4"}"#,
                        ))
                    } else if req == "get_processes" {
                        let p = Processes {
                            process_count: 0,
                            rows: Vec::new(),
                            sampled_at_ms: 1700000000000,
                        };
                        let mut buf = Vec::new();
                        p.encode(&mut buf).expect("encode");
                        Some(Message::binary(buf))
                    } else if req == "get_disks" {
                        Some(Message::text("[]"))
                    } else {
                        None
                    };
                    if let Some(r) = reply {
                        let _ = ws.send(r).await;
                    }
                }
            }
        });
        (addr, saw)
    }

    #[tokio::test]
    async fn probe_falls_back_to_the_legacy_query_carrier_against_a_query_only_agent() {
        let (addr, saw) = query_only_agent(SENTINEL).await;
        let ok = probe_once(
            &format!("ws://{addr}/ws"),
            Some(SENTINEL),
            Duration::from_secs(3),
        )
        .await
        .expect("the legacy query carrier must be answered");
        assert_eq!(ok.hostname, "legacyhost");
        assert_eq!(ok.carrier, TokenCarrier::LegacyQuery);
        assert_eq!(ok.carrier.tag(), "legacy-query");
        assert_eq!(
            saw.lock().unwrap().clone(),
            vec!["header", "legacy-query"],
            "header first, then exactly one legacy retry"
        );
    }

    #[tokio::test]
    async fn probe_reports_auth_refused_when_both_carriers_are_refused() {
        // The fixture expects a different token, so header and legacy-query
        // attempts are both closed: the header error comes back classified.
        let (addr, saw) = query_only_agent("a-different-token").await;
        let e = probe_once(
            &format!("ws://{addr}/ws"),
            Some(SENTINEL),
            Duration::from_secs(3),
        )
        .await
        .expect_err("both carriers refused must fail the probe");
        assert_eq!(
            e,
            "get_metrics: agent closed the connection before replying"
        );
        let d = Diagnosis::from_error(&e);
        assert_eq!(d.kind, ProbeFailure::AuthRefused, "detail: {e}");
        assert_close_guidance_is_uncertain(d.next_action());
        assert!(!e.contains(SENTINEL), "probe error leaked the token: {e}");
        assert_eq!(saw.lock().unwrap().clone(), vec!["header", "legacy-query"]);
    }

    #[tokio::test]
    async fn probe_makes_a_single_attempt_without_a_token() {
        for token in [None, Some("")] {
            let (addr, saw) = query_only_agent(SENTINEL).await;
            let e = probe_once(&format!("ws://{addr}/ws"), token, Duration::from_secs(3))
                .await
                .expect_err("a query-only agent must refuse a tokenless probe");
            assert_eq!(
                ProbeFailure::classify(&e),
                ProbeFailure::AuthRefused,
                "detail: {e}"
            );
            assert_eq!(
                saw.lock().unwrap().clone(),
                vec!["none"],
                "a tokenless probe must not retry on the legacy carrier"
            );
        }
        // A tokenless success reports the header carrier (the only attempt).
        let (addr, saw) = fake_agent(false).await;
        let ok = probe_once(&format!("ws://{addr}/ws"), None, Duration::from_secs(3))
            .await
            .expect("an agent that answers anonymously must pass tokenless");
        assert_eq!(ok.carrier, TokenCarrier::Header);
        assert_eq!(saw.lock().unwrap().connections, 1);
    }

    #[tokio::test]
    async fn a_header_close_before_replying_switches_the_session_to_the_legacy_carrier() {
        let (addr, saw) = query_only_agent(SENTINEL).await;
        let mut cfg = ClientConfig::new(format!("ws://{addr}/ws"), Some(SENTINEL.into()));
        cfg.tick = Duration::from_millis(10);
        cfg.reply_timeout = Duration::from_millis(300);
        cfg.backoff_min = Duration::from_millis(10);
        cfg.backoff_max = Duration::from_millis(50);
        let cfg_check = cfg.clone();
        let events = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let ev_seen = events.clone();
        let task = tokio::spawn(run_with_kill(cfg, None, move |ev| {
            let label = match &ev {
                Event::LegacyCarrier => "legacy-carrier",
                Event::Metrics { .. } => "metrics",
                Event::Connected => "connected",
                _ => "other",
            };
            ev_seen.lock().unwrap().push(label.to_string());
        }));
        wait_for(|| events.lock().unwrap().iter().any(|e| e == "legacy-carrier")).await;
        wait_for(|| events.lock().unwrap().iter().any(|e| e == "metrics")).await;
        task.abort();
        assert_eq!(cfg_check.carrier(), TokenCarrier::LegacyQuery);
        assert_eq!(saw.lock().unwrap().clone(), vec!["header", "legacy-query"]);
        let events = events.lock().unwrap().clone();
        assert_eq!(
            events.iter().filter(|e| *e == "legacy-carrier").count(),
            1,
            "one legacy announcement per session: {events:?}"
        );
    }

    #[tokio::test]
    async fn probe_classifies_agent_style_close_as_auth_refusal() {
        use tokio::net::TcpListener;
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        tokio::spawn(async move {
            // Loop: the probe retries once on the legacy carrier, so both
            // attempts must meet the same close.
            while let Ok((stream, _)) = listener.accept().await {
                let Ok(mut ws) = tokio_tungstenite::accept_async(stream).await else {
                    continue;
                };
                // The agent reads the request and then closes on a bad token.
                let _ = ws.next().await;
                tokio::time::sleep(Duration::from_millis(100)).await;
                let _ = ws.close(None).await;
            }
        });
        let e = probe_once(
            &format!("ws://{addr}/ws"),
            Some(SENTINEL),
            Duration::from_secs(3),
        )
        .await
        .expect_err("an agent-style close must fail the probe");
        let d = Diagnosis::from_error(&e);
        assert_eq!(d.kind, ProbeFailure::AuthRefused, "detail: {e}");
        // F1: the headline describes the observed close, not a confirmed
        // refusal — this wire carries no auth-specific close code.
        assert_eq!(d.headline(), "Closed right after the handshake");
        assert_close_guidance_is_uncertain(d.next_action());
        assert!(!e.contains(SENTINEL), "probe error leaked the token: {e}");
        assert!(
            !d.log_line().contains(SENTINEL),
            "log line leaked the token"
        );
        assert!(!d.message().contains(SENTINEL), "message leaked the token");
    }

    /// F1 regression control: a non-agent WebSocket peer that closes with an
    /// explicit benign code and reason produces the byte-identical error and
    /// the same classification, because the unchanged wire does not carry (or
    /// keep) an auth-specific close signal. The guidance therefore has to
    /// name that possibility instead of asserting a refusal.
    fn assert_close_guidance_is_uncertain(action: &str) {
        for need in [
            "infers",
            "handshake",
            "Both token carriers have already been tried",
            "only one possibility",
            "0.5.3",
            "legacy",
            "agent version",
            "another WebSocket service",
            "host and port point at the EbbTop agent",
            "systemctl --user status ebbtop-agent",
            "re-copy the token",
        ] {
            assert!(
                action.contains(need),
                "close guidance misses {need:?}: {action}"
            );
        }
        assert!(
            !action.contains("private network"),
            "a close after the handshake must not be answered with network checks: {action}"
        );
    }

    /// Reviewer's non-agent close fixture (CloseCode::Normal, "service
    /// shutting down"). Run here as a regression case: the candidate must not
    /// claim to have confirmed a token refusal from it.
    #[tokio::test]
    async fn non_agent_normal_close_is_indistinguishable_and_guidance_says_so() {
        use tokio::net::TcpListener;
        use tokio_tungstenite::tungstenite::protocol::CloseFrame;
        use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let Ok(mut ws) = tokio_tungstenite::accept_async(stream).await else {
                    continue;
                };
                let _ = ws.next().await;
                let _ = ws
                    .close(Some(CloseFrame {
                        code: CloseCode::Normal,
                        reason: "service shutting down".into(),
                    }))
                    .await;
            }
        });
        let e = probe_once(
            &format!("ws://{addr}/ws"),
            Some(SENTINEL),
            Duration::from_secs(3),
        )
        .await
        .expect_err("a benign non-agent close must fail the probe");
        assert_eq!(
            e, "get_metrics: agent closed the connection before replying",
            "the wire no longer hides the non-agent close; revisit the guidance"
        );
        let d = Diagnosis::from_error(&e);
        assert_eq!(d.kind, ProbeFailure::AuthRefused);
        assert_close_guidance_is_uncertain(d.next_action());
        assert!(!d.message().contains(SENTINEL));
    }

    /// Reviewer's second non-agent close fixture (CloseCode::Policy, "go
    /// away"): the reason is discarded by the unchanged client, so this is
    /// the same case as far as a user can tell.
    #[tokio::test]
    async fn non_agent_policy_close_is_indistinguishable_and_guidance_says_so() {
        use tokio::net::TcpListener;
        use tokio_tungstenite::tungstenite::protocol::CloseFrame;
        use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let Ok(mut ws) = tokio_tungstenite::accept_async(stream).await else {
                    continue;
                };
                let _ = ws.next().await;
                let _ = ws
                    .close(Some(CloseFrame {
                        code: CloseCode::Policy,
                        reason: "go away".into(),
                    }))
                    .await;
            }
        });
        let e = probe_once(
            &format!("ws://{addr}/ws"),
            Some(SENTINEL),
            Duration::from_secs(3),
        )
        .await
        .expect_err("a policy close must fail the probe");
        assert_eq!(
            e,
            "get_metrics: agent closed the connection before replying"
        );
        let d = Diagnosis::from_error(&e);
        assert_eq!(d.kind, ProbeFailure::AuthRefused);
        assert_close_guidance_is_uncertain(d.next_action());
        assert!(!d.message().contains(SENTINEL));
    }

    #[tokio::test]
    async fn probe_classifies_silent_listener_as_timeout() {
        use tokio::net::TcpListener;
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        tokio::spawn(async move {
            // Accept, then never answer: a firewall drop or a hung agent.
            let (_stream, _) = listener.accept().await.expect("accept");
            tokio::time::sleep(Duration::from_secs(2)).await;
        });
        let e = probe_once(
            &format!("ws://{addr}/ws"),
            Some(SENTINEL),
            Duration::from_millis(300),
        )
        .await
        .expect_err("a silent listener must time out");
        let d = Diagnosis::from_error(&e);
        assert_eq!(d.kind, ProbeFailure::Timeout, "detail: {e}");
        assert!(!e.contains(SENTINEL), "probe error leaked the token: {e}");
        // Ambiguous by construction: the action must name the checks that
        // separate IP, private network, port and a stopped agent.
        for word in ["IP", "network", "port", "agent"] {
            assert!(
                d.next_action().contains(word),
                "guidance misses {word}: {}",
                d.next_action()
            );
        }
    }

    #[tokio::test]
    async fn probe_classifies_refused_port_as_unreachable() {
        let e = probe_once(
            "ws://127.0.0.1:1/ws",
            Some(SENTINEL),
            Duration::from_secs(2),
        )
        .await
        .expect_err("closed port must fail");
        let d = Diagnosis::from_error(&e);
        assert_eq!(d.kind, ProbeFailure::Unreachable, "detail: {e}");
        assert!(
            d.next_action().contains("private network"),
            "not actionable: {}",
            d.next_action()
        );
        assert!(!e.contains(SENTINEL), "probe error leaked the token: {e}");
    }

    #[tokio::test]
    async fn probe_classifies_plain_http_answer_as_not_agent() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        tokio::spawn(async move {
            let (mut s, _) = listener.accept().await.expect("accept");
            let mut buf = [0u8; 2048];
            let _ = s.read(&mut buf).await;
            let _ = s
                .write_all(b"HTTP/1.1 404 Not Found\r\ncontent-length: 0\r\n\r\n")
                .await;
        });
        let e = probe_once(
            &format!("ws://{addr}/ws"),
            Some(SENTINEL),
            Duration::from_secs(3),
        )
        .await
        .expect_err("a plain HTTP answer must fail the probe");
        let d = Diagnosis::from_error(&e);
        assert_eq!(d.kind, ProbeFailure::NotAgent, "detail: {e}");
        assert!(
            d.next_action().contains("port"),
            "not actionable: {}",
            d.next_action()
        );
    }

    #[test]
    fn every_class_has_its_own_headline_and_action() {
        let all = [
            ProbeFailure::AuthRefused,
            ProbeFailure::Unreachable,
            ProbeFailure::Timeout,
            ProbeFailure::NotAgent,
            ProbeFailure::Ambiguous,
        ];
        for (i, a) in all.iter().enumerate() {
            assert!(!a.headline().is_empty() && !a.next_action().is_empty());
            for b in &all[i + 1..] {
                assert_ne!(a.headline(), b.headline(), "classes share a headline");
                assert_ne!(a.next_action(), b.next_action(), "classes share an action");
                assert_ne!(a.tag(), b.tag(), "classes share a log tag");
            }
        }
        // The one distinction the card names explicitly.
        assert!(
            !ProbeFailure::AuthRefused
                .next_action()
                .contains("private network"),
            "an auth refusal must not be answered with network checks"
        );
        assert!(
            !ProbeFailure::Unreachable
                .next_action()
                .contains("Re-copy the token"),
            "a failed network path must not be answered with the token"
        );
    }

    #[test]
    fn classification_reads_the_most_specific_evidence() {
        // The current neutral marker and the legacy wording both classify as
        // a refused close (old strings may still be in flight).
        assert_eq!(
            ProbeFailure::classify("get_metrics: agent closed the connection before replying"),
            ProbeFailure::AuthRefused
        );
        assert_eq!(
            ProbeFailure::classify("get_metrics: agent closed the connection (wrong token?)"),
            ProbeFailure::AuthRefused
        );
        assert_eq!(
            ProbeFailure::classify("get_metrics: no reply within 5000 ms"),
            ProbeFailure::Timeout
        );
        assert_eq!(
            ProbeFailure::classify("connect timed out"),
            ProbeFailure::Timeout
        );
        assert_eq!(
            ProbeFailure::classify("IO error: Connection refused (os error 111)"),
            ProbeFailure::Unreachable
        );
        assert_eq!(
            ProbeFailure::classify(
                "failed to lookup address information: Name or service not known"
            ),
            ProbeFailure::Unreachable
        );
        assert_eq!(
            ProbeFailure::classify("HTTP error: 404 Not Found"),
            ProbeFailure::NotAgent
        );
        assert_eq!(
            ProbeFailure::classify(
                "Protocol error: Missing, duplicated or incorrect header sec-websocket-accept"
            ),
            ProbeFailure::NotAgent
        );
        assert_eq!(
            ProbeFailure::classify("something else entirely"),
            ProbeFailure::Ambiguous
        );
    }

    #[test]
    fn scrub_removes_a_token_bearing_url_without_knowing_the_secret() {
        assert_eq!(
            scrub("bad ws://h:1/ws?token=abc"),
            "bad ws://h:1/ws?token=<token>"
        );
        assert_eq!(scrub("x?token=abc&b=1"), "x?token=<token>&b=1");
        assert_eq!(scrub("no query here"), "no query here");
        let d = Diagnosis::from_error(&format!("bad ws://h:1/ws?token={SENTINEL}"));
        assert!(
            !d.detail.contains(SENTINEL),
            "scrub missed the token: {}",
            d.detail
        );
        assert!(!d.log_line().contains(SENTINEL));
        assert!(!d.message().contains(SENTINEL));
    }

    #[test]
    fn diagnosis_detail_is_scrubbed_even_when_the_upstream_error_is_not() {
        // Defence in depth: a library that echoes the URL must not leak it.
        let d = Diagnosis::from_error(&format!("connect failed ws://h:1/ws?token={SENTINEL}"));
        assert!(!d.detail.contains(SENTINEL), "detail: {}", d.detail);
        assert!(
            d.detail.contains("<token>"),
            "detail lost the marker: {}",
            d.detail
        );
    }
}
