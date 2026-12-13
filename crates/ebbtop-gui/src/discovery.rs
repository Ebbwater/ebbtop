//! Discovery scan and pairing-code exchange for onboarding and Settings.
//!
//! Both halves are operator-initiated, bounded and cancellable, and both run
//! on their own thread so a blocked socket or a slow host can never stall a
//! frame:
//!
//! * [`scan_blocking`] sends at most [`pairing::SCAN_PROBES`] datagrams of
//!   [`pairing::DISCOVERY_REQUEST`] to a fixed target set (this segment's
//!   limited broadcast plus loopback) and stops after [`pairing::SCAN_WINDOW_MS`],
//!   at [`pairing::SCAN_MAX_HOSTS`] replies, or when the user cancels. It
//!   binds no listening port and needs no privilege. Extra typed/tailnet
//!   unicast targets ([`scan_blocking_targets`]) get two rounds spaced over
//!   the responder's per-source limit inside a longer window; the agent
//!   side is unchanged — it has always answered a unicast probe.
//! * [`exchange_blocking`] is one `POST /pair` with the code in the JSON
//!   *body*. The code never reaches a URL, a log line or an error detail, and
//!   the token it returns goes straight to the caller — the credential store
//!   is the only place it is written.
//!
//! Neither function prints anything.

use std::io::ErrorKind;
use std::net::{Ipv4Addr, SocketAddr, ToSocketAddrs, UdpSocket};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::{Duration, Instant};

use ebbtop_core::pairing::{
    self, DISCOVERY_PORT, DISCOVERY_REQUEST, DiscoveredAgent, PairError, PairRequest,
    ParsedProbeTargets,
};
use egui::RichText;

use crate::l10n::{self, Key, Locale};
use crate::widgets as w;

/// Where a scan sends its probes: this segment's limited broadcast (finds
/// every agent on the L2 segment without knowing an address) and loopback (a
/// local agent, even when broadcast is filtered).
pub fn default_targets(port: u16) -> Vec<SocketAddr> {
    vec![
        SocketAddr::from((Ipv4Addr::BROADCAST, port)),
        SocketAddr::from((Ipv4Addr::LOCALHOST, port)),
    ]
}

/// Resolve the hostname half of a typed probe target (on the caller's scan
/// thread — DNS can block) and flatten everything to socket addresses at
/// `port`. Literal IPs pass through in input order; each hostname
/// contributes at most four IPv4 addresses. The combined literal+resolved
/// total may not exceed [`pairing::SCAN_MAX_EXTRA_TARGETS`].
pub fn resolve_probe_targets(
    parsed: &ParsedProbeTargets,
    port: u16,
) -> Result<Vec<SocketAddr>, String> {
    let mut out: Vec<SocketAddr> = Vec::new();
    let push = |addr: SocketAddr, out: &mut Vec<SocketAddr>| -> Result<(), String> {
        if !out.contains(&addr) {
            if out.len() >= pairing::SCAN_MAX_EXTRA_TARGETS {
                return Err(format!(
                    "too many probe targets (cap {})",
                    pairing::SCAN_MAX_EXTRA_TARGETS
                ));
            }
            out.push(addr);
        }
        Ok(())
    };
    for ip in &parsed.ips {
        push(SocketAddr::from((*ip, port)), &mut out)?;
    }
    for host in &parsed.hostnames {
        let addrs = (host.as_str(), port)
            .to_socket_addrs()
            .map_err(|e| format!("could not resolve `{host}`: {e}"))?;
        let mut saw_v6 = false;
        let mut taken = 0usize;
        for a in addrs {
            match a.ip() {
                std::net::IpAddr::V4(_) => {
                    if taken >= 4 {
                        break;
                    }
                    taken += 1;
                    push(a, &mut out)?;
                }
                std::net::IpAddr::V6(_) => saw_v6 = true,
            }
        }
        if taken == 0 {
            return Err(if saw_v6 {
                format!(
                    "`{host}`: IPv6 probing is not supported yet (use its IPv4/tailnet address)"
                )
            } else {
                format!("could not resolve `{host}` to an IPv4 address")
            });
        }
    }
    Ok(out)
}

/// Merge extra targets in priority order (typed first, then tailnet peers),
/// deduped, capped at `cap`. Sources already in `priority` win their place.
pub fn merge_extra_targets(
    priority: Vec<SocketAddr>,
    rest: &[SocketAddr],
    cap: usize,
) -> Vec<SocketAddr> {
    // Dedupe within the priority list itself, preserving order.
    let mut out = priority;
    let mut seen: Vec<SocketAddr> = Vec::new();
    out.retain(|a| {
        if seen.contains(a) {
            false
        } else {
            seen.push(*a);
            true
        }
    });
    for a in rest {
        if out.len() >= cap {
            break;
        }
        if !out.contains(a) {
            out.push(*a);
        }
    }
    out
}

/// Whether a recv error ends the scan or is just "nobody there". Timeout is
/// always benign. ICMP port-unreachable from a probed unicast host (a closed
/// UDP port on a non-agent) surfaces as `ConnectionReset`/`ConnectionRefused`
/// on some platforms (notably Windows) — benign exactly when the user asked
/// us to probe specific hosts, fatal otherwise (we cannot tell a dead
/// socket from a dead host on the plain broadcast set).
fn is_swallowed_recv_error(kind: ErrorKind, has_extra_targets: bool) -> bool {
    matches!(kind, ErrorKind::WouldBlock | ErrorKind::TimedOut)
        || (has_extra_targets
            && matches!(
                kind,
                ErrorKind::ConnectionReset | ErrorKind::ConnectionRefused
            ))
}

/// One bounded, cancellable discovery scan over the broadcast+loopback set
/// only. Returns the agents that answered with a current discovery reply,
/// in reply order, at most `max_hosts`.
///
/// A datagram that is not this protocol, at this version, from a named agent
/// is dropped by [`pairing::decode_discovery_reply`], so a foreign UDP reply
/// can never become a row in the picker.
pub fn scan_blocking(
    targets: &[SocketAddr],
    window: Duration,
    max_hosts: usize,
    cancel: &AtomicBool,
) -> Result<Vec<DiscoveredAgent>, String> {
    scan_blocking_targets(targets, &[], window, max_hosts, cancel)
}

/// As [`scan_blocking`], plus extra unicast targets (typed/tailnet). The
/// broadcast set keeps its three fast rounds; extras get
/// [`pairing::SCAN_EXTRA_PROBES`] rounds spaced
/// [`pairing::SCAN_EXTRA_PROBE_GAP_MS`] apart — just over the responder's
/// one-reply-per-source-per-second limit, so a reply suppressed by a
/// just-answered broadcast probe is retried in round two. When extras are
/// probed, an agent answering from two addresses (LAN + tailnet) collapses
/// to one row by its per-boot nonce.
pub fn scan_blocking_targets(
    broadcast_targets: &[SocketAddr],
    extra_targets: &[SocketAddr],
    window: Duration,
    max_hosts: usize,
    cancel: &AtomicBool,
) -> Result<Vec<DiscoveredAgent>, String> {
    let sock = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))
        .map_err(|e| format!("could not open a discovery socket: {e}"))?;
    // Broadcast needs the option; a platform that refuses it still scans
    // unicast targets (loopback), so this is best effort.
    let _ = sock.set_broadcast(true);
    let _ = sock.set_read_timeout(Some(Duration::from_millis(120)));

    let has_extra = !extra_targets.is_empty();
    let deadline = Instant::now() + window;
    let mut probes: Vec<Instant> = Vec::new();
    let mut extra_probes: Vec<Instant> = Vec::new();
    let mut found: Vec<DiscoveredAgent> = Vec::new();
    let mut buf = [0u8; pairing::DISCOVERY_REPLY_MAX];

    while Instant::now() < deadline && !cancel.load(Ordering::Relaxed) {
        // Re-send while the window is open: the responder answers at most
        // once per source per second, so one datagram is not always enough.
        let due = probes
            .last()
            .map(|t| t.elapsed() >= Duration::from_millis(pairing::SCAN_PROBE_GAP_MS))
            .unwrap_or(true);
        if probes.len() < pairing::SCAN_PROBES && due {
            for t in broadcast_targets {
                let _ = sock.send_to(DISCOVERY_REQUEST, t);
            }
            probes.push(Instant::now());
        }
        let extra_due = extra_probes
            .last()
            .map(|t| t.elapsed() >= Duration::from_millis(pairing::SCAN_EXTRA_PROBE_GAP_MS))
            .unwrap_or(true);
        if has_extra && extra_probes.len() < pairing::SCAN_EXTRA_PROBES && extra_due {
            for t in extra_targets {
                let _ = sock.send_to(DISCOVERY_REQUEST, t);
            }
            extra_probes.push(Instant::now());
        }
        match sock.recv_from(&mut buf) {
            Ok((n, src)) => {
                let Some(reply) = pairing::decode_discovery_reply(&buf[..n]) else {
                    continue;
                };
                let agent = DiscoveredAgent::from_reply(src.ip(), &reply);
                let same_agent = found.iter().any(|a| {
                    (a.addr == agent.addr && a.nonce == agent.nonce)
                        || (has_extra && !agent.nonce.is_empty() && a.nonce == agent.nonce)
                });
                if same_agent {
                    continue;
                }
                found.push(agent);
                if found.len() >= max_hosts {
                    break;
                }
            }
            Err(e) if is_swallowed_recv_error(e.kind(), has_extra) => {}
            Err(e) => return Err(format!("discovery stopped: {e}")),
        }
    }
    Ok(found)
}

/// The scan thread's whole job: parse the typed targets, resolve hostnames,
/// fold in online Tailscale peers (silent when unavailable), then probe.
/// Typed targets win the shared cap; peers fill what is left. Cancellation
/// is honoured between phases (the probe loop checks it per receive, the
/// subprocess runner per poll).
fn run_scan(extra_text: String, cancel: &AtomicBool) -> Result<ScanOutcome, ScanFailure> {
    let done = |agents: Vec<DiscoveredAgent>| ScanOutcome {
        agents,
        tailnet_peers_probed: 0,
    };
    if cancel.load(Ordering::Relaxed) {
        return Ok(done(Vec::new()));
    }
    let parsed = pairing::parse_probe_targets(&extra_text).map_err(|e| ScanFailure {
        detail: e.to_string(),
        key: Some(Key::BadProbeTarget),
    })?;
    let typed = resolve_probe_targets(&parsed, DISCOVERY_PORT).map_err(|e| ScanFailure {
        detail: e,
        key: Some(Key::BadProbeTarget),
    })?;
    let broadcast = default_targets(DISCOVERY_PORT);
    // A typed copy of a default target adds nothing; drop it so it cannot
    // masquerade as an "extra" (which would widen the window for nothing).
    let typed: Vec<SocketAddr> = typed
        .into_iter()
        .filter(|a| !broadcast.contains(a))
        .collect();
    let typed_count = typed.len();
    let peer_targets: Vec<SocketAddr> = crate::tailscale_peers::peer_ipv4s(cancel)
        .into_iter()
        .map(|ip| SocketAddr::from((ip, DISCOVERY_PORT)))
        .collect();
    let extra = merge_extra_targets(typed, &peer_targets, pairing::SCAN_MAX_EXTRA_TARGETS);
    let peers_probed = extra.len().saturating_sub(typed_count);
    if cancel.load(Ordering::Relaxed) {
        return Ok(done(Vec::new()));
    }
    let has_extra = !extra.is_empty();
    let window = Duration::from_millis(if has_extra {
        pairing::SCAN_EXTRA_WINDOW_MS
    } else {
        pairing::SCAN_WINDOW_MS
    });
    let agents = if has_extra {
        scan_blocking_targets(&broadcast, &extra, window, pairing::SCAN_MAX_HOSTS, cancel)
    } else {
        scan_blocking(&broadcast, window, pairing::SCAN_MAX_HOSTS, cancel)
    }
    .map_err(ScanFailure::from)?;
    Ok(ScanOutcome {
        agents,
        tailnet_peers_probed: peers_probed,
    })
}

/// One `POST /pair`: the code in the body, a five second deadline, and the
/// reply body classified into a [`PairError`] the UI can act on. A non-2xx
/// status is a refusal from the agent (404/403/429/400), not a transport
/// failure.
pub fn exchange_blocking(
    pair_url: &str,
    code: &str,
    label: Option<String>,
    fallback_name: &str,
) -> Result<PairOutcome, PairError> {
    let body = serde_json::to_string(&PairRequest {
        code: code.to_string(),
        label,
    })
    .map_err(|e| PairError::from_transport(&format!("cannot encode the pairing request: {e}")))?;
    let client = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(5))
        .connect_timeout(Duration::from_secs(3))
        .build()
        .map_err(|e| {
            PairError::from_transport(&format!("cannot start the pairing request: {e}"))
        })?;
    let resp = client
        .post(pair_url)
        .header("content-type", "application/json")
        .header("cache-control", "no-store")
        .body(body)
        .send()
        .map_err(|e| PairError::from_transport(&error_chain(&e)))?;
    let status = resp.status().as_u16();
    let text = resp.text().unwrap_or_default();
    if !(200..300).contains(&status) {
        return Err(PairError::from_status(status, &text));
    }
    let reply = pairing::pair_response(&text)?;
    Ok(PairOutcome {
        token: reply.token,
        host: if reply.host.trim().is_empty() {
            fallback_name.to_string()
        } else {
            reply.host
        },
        agent_version: reply.agent_version,
        scope: reply.scope,
    })
}

/// Join a request error with its sources. `reqwest`'s own Display is only
/// "error sending request for url (…)", which classifies as ambiguous; the
/// cause that decides the class ("Connection refused", "operation timed out")
/// is one level down the chain.
fn error_chain(e: &(dyn std::error::Error + 'static)) -> String {
    let mut out: Vec<String> = Vec::new();
    let mut cur: Option<&(dyn std::error::Error + 'static)> = Some(e);
    while let Some(err) = cur {
        let t = err.to_string();
        if !out.last().is_some_and(|prev| prev.contains(&t)) {
            out.push(t);
        }
        cur = err.source();
    }
    out.join(": ")
}

/// What a successful exchange hands back. `token` is a secret: it is written
/// to the credential store and kept in memory, never rendered or logged.
#[derive(Clone, PartialEq)]
pub struct PairOutcome {
    pub token: String,
    pub host: String,
    pub agent_version: String,
    pub scope: String,
}

impl std::fmt::Debug for PairOutcome {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Never the token: a debug print can reach a log (same rule as
        // `Pairing`'s Debug below).
        f.debug_struct("PairOutcome")
            .field("token", &"***")
            .field("host", &self.host)
            .field("agent_version", &self.agent_version)
            .field("scope", &self.scope)
            .finish()
    }
}

/// What a finished scan hands back: the agents, plus how many Tailscale
/// peers were probed (for the honest count note — peer addresses/names
/// themselves never reach the UI state).
struct ScanOutcome {
    agents: Vec<DiscoveredAgent>,
    tailnet_peers_probed: usize,
}

/// A failed scan: a detail string plus the localized template that wraps
/// it (`None` paints the canonical detail verbatim, as before).
struct ScanFailure {
    detail: String,
    key: Option<Key>,
}

impl From<String> for ScanFailure {
    fn from(detail: String) -> Self {
        Self { detail, key: None }
    }
}

/// A finished or in-flight scan, plus the list it produced. One instance per
/// surface (wizard, Settings).
#[derive(Default)]
pub struct Discovery {
    pub agents: Vec<DiscoveredAgent>,
    /// What the user typed as extra probe targets (host/IP/network). Parsed
    /// and resolved on the scan thread at `start()`, never on a frame.
    pub extra_target_text: String,
    /// Tailscale peers the last finished scan probed (0 when the last scan
    /// had none, or has not finished). A count, never peer data.
    pub tailnet_peers_probed: usize,
    pub scanning: bool,
    /// At least one scan has finished, so "nothing found" is a result rather
    /// than the initial state.
    pub finished: bool,
    pub msg: Option<String>,
    /// Template for `msg`: `None` paints the detail verbatim (a canonical
    /// diagnostic string from the scan thread), `Some(key)` wraps it in the
    /// localized sentence that names what failed.
    pub msg_key: Option<Key>,
    /// Set when the pair-command copy button is clicked, for short feedback.
    copied_at: Option<Instant>,
    rx: Option<Receiver<Result<ScanOutcome, ScanFailure>>>,
    cancel: Option<Arc<AtomicBool>>,
}

/// Canonical command text. It stays verbatim in every locale, like host data.
const PAIR_COMMAND: &str = "ebbtop-agent --pair";

impl std::fmt::Debug for Discovery {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Discovery")
            .field("agents", &self.agents.len())
            .field("scanning", &self.scanning)
            .field("finished", &self.finished)
            .finish()
    }
}

impl Discovery {
    /// Drain the scan thread's result, if it has one.
    pub fn poll(&mut self) {
        let Some(rx) = self.rx.as_ref() else { return };
        match rx.try_recv() {
            Ok(Ok(outcome)) => {
                self.rx = None;
                self.cancel = None;
                self.scanning = false;
                self.finished = true;
                self.agents = outcome.agents;
                self.tailnet_peers_probed = outcome.tailnet_peers_probed;
                self.msg = None;
                self.msg_key = None;
            }
            Ok(Err(e)) => {
                self.rx = None;
                self.cancel = None;
                self.scanning = false;
                self.finished = true;
                self.agents.clear();
                self.tailnet_peers_probed = 0;
                self.msg = Some(e.detail);
                self.msg_key = e.key;
            }
            Err(TryRecvError::Disconnected) => {
                self.rx = None;
                self.cancel = None;
                self.scanning = false;
            }
            Err(TryRecvError::Empty) => {}
        }
    }

    /// Start a scan on its own thread. A second start while one is running is
    /// ignored: the button is a toggle in the UI, and one socket per click is
    /// enough.
    pub fn start(&mut self) {
        if self.scanning {
            return;
        }
        let (tx, rx) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let flag = cancel.clone();
        self.rx = Some(rx);
        self.cancel = Some(cancel);
        self.scanning = true;
        self.finished = false;
        self.agents.clear();
        self.msg = None;
        self.msg_key = None;
        self.copied_at = None;
        self.tailnet_peers_probed = 0;
        let extra_text = self.extra_target_text.clone();
        let spawned = std::thread::Builder::new()
            .name("ebbtop-discover".into())
            .spawn(move || {
                let r = run_scan(extra_text, &flag);
                let _ = tx.send(r);
            });
        if let Err(e) = spawned {
            self.scanning = false;
            self.rx = None;
            self.cancel = None;
            self.msg = Some(e.to_string());
            self.msg_key = Some(Key::ScanStartFailed);
        }
    }

    /// Ask the running scan to stop at its next receive. The list keeps
    /// whatever it had already collected.
    pub fn cancel(&mut self) {
        if let Some(c) = &self.cancel {
            c.store(true, Ordering::Relaxed);
        }
    }

    /// Draw the scan controls, the honest limits, the empty state and the
    /// discovered rows. Returns the index of the row whose "Use this host"
    /// was clicked.
    pub fn draw(&mut self, ui: &mut egui::Ui, locale: Locale) -> Option<usize> {
        let mut picked = None;
        ui.horizontal(|ui| {
            if self.scanning {
                if ui.button(l10n::text(locale, Key::ScanCancel)).clicked() {
                    self.cancel();
                }
                ui.label(RichText::new(l10n::text(locale, Key::ScanningSegment)).color(w::dim()));
            } else if ui
                .button(l10n::text(locale, Key::BtnFindAgents))
                .on_hover_text(l10n::text(locale, Key::HoverFindAgents))
                .clicked()
            {
                self.start();
            }
        });
        ui.add(
            egui::Label::new(
                RichText::new(l10n::text(locale, Key::ScanScopeNote))
                    .small()
                    .color(w::dim()),
            )
            .wrap(),
        );
        egui::Grid::new("probe_target")
            .num_columns(2)
            .spacing([8.0, 6.0])
            .show(ui, |ui| {
                ui.label(l10n::text(locale, Key::LabelProbeTarget));
                ui.add_enabled(
                    !self.scanning,
                    egui::TextEdit::singleline(&mut self.extra_target_text)
                        .desired_width(240.0)
                        .hint_text(l10n::text(locale, Key::HintProbeTarget))
                        .char_limit(256),
                )
                .accessible_name(l10n::text(locale, Key::LabelProbeTarget));
                ui.end_row();
            });
        if self.tailnet_peers_probed > 0 {
            ui.label(
                RichText::new(l10n::fmt(
                    locale,
                    Key::TailnetPeersNote,
                    &[&self.tailnet_peers_probed.to_string()],
                ))
                .small()
                .color(w::dim()),
            );
        }
        if let Some(m) = &self.msg {
            let text = match self.msg_key {
                Some(k) => l10n::fmt(locale, k, &[m]),
                // A canonical diagnostic string: painted verbatim.
                None => m.clone(),
            };
            ui.add(egui::Label::new(RichText::new(text).color(w::bad())).wrap());
        }
        if !self.agents.is_empty() {
            egui::ScrollArea::vertical()
                .id_salt("discovered-agents")
                .max_height(132.0)
                .show(ui, |ui| {
                    for (i, a) in self.agents.iter().enumerate() {
                        ui.horizontal(|ui| {
                            ui.label(RichText::new(&a.name).strong().color(w::text()));
                            ui.label(
                                RichText::new(format!("v{}", a.agent_version))
                                    .small()
                                    .color(w::dim()),
                            );
                            ui.label(
                                RichText::new(format!("{}:{}", a.host(), a.port))
                                    .monospace()
                                    .small()
                                    .color(w::dim()),
                            );
                            if ui
                                .button(l10n::text(locale, Key::BtnUseThisHost))
                                .on_hover_text(l10n::text(locale, Key::HoverUseThisHost))
                                .clicked()
                            {
                                picked = Some(i);
                            }
                        });
                    }
                });
        } else if self.finished && !self.scanning && self.msg.is_none() {
            ui.add(
                egui::Label::new(
                    RichText::new(l10n::text(locale, Key::NoAgentAnswered))
                        .small()
                        .color(w::warn()),
                )
                .wrap(),
            );
            ui.add_space(4.0);
            ui.label(
                RichText::new(l10n::text(locale, Key::CoachRunOnHost))
                    .small()
                    .color(w::dim()),
            );
            ui.horizontal(|ui| {
                ui.label(RichText::new(PAIR_COMMAND).monospace());
                if ui
                    .button(l10n::text(locale, Key::BtnCopyPairCommand))
                    .clicked()
                {
                    ui.ctx().copy_text(PAIR_COMMAND.to_owned());
                    self.copied_at = Some(Instant::now());
                }
                if self
                    .copied_at
                    .is_some_and(|at| at.elapsed() < Duration::from_secs(2))
                {
                    ui.label(
                        RichText::new(l10n::text(locale, Key::CoachCopied))
                            .small()
                            .color(w::ok()),
                    );
                }
            });
            for key in [
                Key::CoachCauseSegment,
                Key::CoachCauseFirewall,
                Key::CoachCauseInstall,
            ] {
                ui.horizontal(|ui| {
                    ui.label(RichText::new("·").color(w::dim()));
                    ui.add(
                        egui::Label::new(
                            RichText::new(l10n::text(locale, key))
                                .small()
                                .color(w::text()),
                        )
                        .wrap(),
                    );
                });
            }
            ui.add(
                egui::Label::new(
                    RichText::new(l10n::text(locale, Key::CoachManualOk))
                        .small()
                        .color(w::dim()),
                )
                .wrap(),
            );
        }
        picked
    }
}

/// What a click in the code-entry block asks the app to do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PairAction {
    None,
    Start,
    Cancel,
}

/// Code entry for one chosen host: a name for the source, the address it will
/// pair with, the digits the user is typing, and the last classified failure.
#[derive(Default)]
pub struct Pairing {
    pub name: String,
    pub url: String,
    pub code: String,
    pub busy: bool,
    pub error: Option<PairError>,
    pub msg: Option<String>,
    /// Template for `msg`, as on [`Discovery::msg_key`].
    pub msg_key: Option<Key>,
    rx: Option<Receiver<Result<PairOutcome, PairError>>>,
}

impl std::fmt::Debug for Pairing {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Never the code or the token: a debug print can reach a log.
        f.debug_struct("Pairing")
            .field("name", &self.name)
            .field("url", &self.url)
            .field("busy", &self.busy)
            .field("error", &self.error)
            .finish()
    }
}

impl Pairing {
    /// Prompt for an agent the scan found.
    pub fn for_agent(a: &DiscoveredAgent) -> Self {
        Self {
            name: a.name.clone(),
            url: a.url(),
            ..Self::default()
        }
    }

    /// Prompt for a host the user typed themselves (the manual path still
    /// pairs: discovery is a convenience, not a requirement).
    pub fn for_address(name: &str, url: &str) -> Self {
        // Show the address the exchange will actually use (bare host gains
        // ws://, :45976 and /ws), so the prompt cannot imply a different host.
        let url =
            ebbtop_core::client::normalize_base_url(url).unwrap_or_else(|_| url.trim().to_string());
        Self {
            name: name.trim().to_string(),
            url,
            ..Self::default()
        }
    }

    /// Drain the exchange thread. Returns the outcome once on success; a
    /// failure is classified into `error` and stays there until the next try.
    pub fn poll(&mut self) -> Option<PairOutcome> {
        let rx = self.rx.as_ref()?;
        match rx.try_recv() {
            Ok(Ok(o)) => {
                self.rx = None;
                self.busy = false;
                self.error = None;
                self.msg = None;
                self.msg_key = None;
                Some(o)
            }
            Ok(Err(e)) => {
                self.rx = None;
                self.busy = false;
                self.error = Some(e);
                None
            }
            Err(TryRecvError::Disconnected) => {
                self.rx = None;
                self.busy = false;
                self.error = Some(PairError::bad_reply(
                    "the pairing worker stopped without a reply",
                ));
                None
            }
            Err(TryRecvError::Empty) => None,
        }
    }

    /// Validate the code locally (a malformed code must not spend one of
    /// this address's five attempts against the pending code), then exchange
    /// it on a worker thread.
    pub fn start(&mut self) {
        if self.busy {
            return;
        }
        let code = match pairing::clean_pair_code(&self.code) {
            Ok(c) => c,
            Err(e) => {
                self.error = None;
                // A canonical core message (no code in it): painted verbatim.
                self.msg = Some(e);
                self.msg_key = None;
                return;
            }
        };
        let url = match pairing::pair_url(&self.url) {
            Ok(u) => u,
            Err(e) => {
                self.msg = Some(e.to_string());
                self.msg_key = Some(Key::PairAddrBad);
                return;
            }
        };
        let (tx, rx) = mpsc::channel();
        self.rx = Some(rx);
        self.busy = true;
        self.error = None;
        self.msg = None;
        self.msg_key = None;
        let label = Some(self.name.clone());
        let name = self.name.clone();
        let spawned = std::thread::Builder::new()
            .name("ebbtop-pair".into())
            .spawn(move || {
                let r = exchange_blocking(&url, &code, label, &name);
                let _ = tx.send(r);
            });
        if let Err(e) = spawned {
            self.busy = false;
            self.rx = None;
            self.msg = Some(e.to_string());
            self.msg_key = Some(Key::PairStartFailed);
        }
    }

    /// Draw the prompt. The caller starts the exchange (or drops the prompt)
    /// from the returned action.
    pub fn draw(&mut self, ui: &mut egui::Ui, locale: Locale) -> PairAction {
        let mut action = PairAction::None;
        ui.add_space(4.0);
        ui.separator();
        ui.label(
            RichText::new(l10n::fmt(locale, Key::PairWith, &[&self.name]))
                .strong()
                .color(w::text()),
        );
        ui.add(
            egui::Label::new(
                RichText::new(l10n::fmt(locale, Key::PairCodeHint, &[&self.url]))
                    .small()
                    .color(w::dim()),
            )
            .wrap(),
        );
        ui.horizontal(|ui| {
            ui.label(l10n::text(locale, Key::LabelPairingCode));
            ui.add(
                egui::TextEdit::singleline(&mut self.code)
                    .desired_width(88.0)
                    .hint_text(l10n::text(locale, Key::HintSixDigits))
                    .char_limit(12),
            )
            .accessible_name(l10n::text(locale, Key::LabelPairingCode));
            let pair = ui
                .add_enabled(
                    !self.busy,
                    egui::Button::new(l10n::text(locale, Key::BtnPair)),
                )
                .on_hover_text(l10n::text(locale, Key::HoverPairExchange));
            if pair.clicked() {
                action = PairAction::Start;
            }
            if ui.button(l10n::text(locale, Key::BtnCancel)).clicked() {
                action = PairAction::Cancel;
            }
        });
        if self.busy {
            ui.label(RichText::new(l10n::text(locale, Key::PairBusy)).color(w::dim()));
        }
        if let Some(e) = &self.error {
            // Classified by the stable `PairFailure` variant, never by English
            // prose; the detail stays the scrubbed canonical text.
            w::error_block(
                ui,
                locale,
                l10n::pair_failure_headline(locale, e),
                l10n::pair_failure_next_action(locale, e),
                &e.detail,
            );
        }
        if let Some(m) = &self.msg {
            let text = match self.msg_key {
                Some(k) => l10n::fmt(locale, k, &[m]),
                None => m.clone(),
            };
            ui.add(egui::Label::new(RichText::new(text).color(w::warn())).wrap());
        }
        action
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::{TcpListener, TcpStream};
    use std::sync::Mutex;

    /// A discovery responder on loopback: answers `reply` to the exact
    /// request, once per received probe, and stays otherwise silent.
    fn responder(reply: &[u8]) -> SocketAddr {
        let sock = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).expect("bind responder");
        let addr = sock.local_addr().expect("responder addr");
        let reply = reply.to_vec();
        std::thread::spawn(move || {
            let mut buf = [0u8; 256];
            while let Ok((n, src)) = sock.recv_from(&mut buf) {
                if &buf[..n] == DISCOVERY_REQUEST {
                    let _ = sock.send_to(&reply, src);
                }
            }
        });
        addr
    }

    /// A TCP fixture that answers exactly one HTTP request with `status` and
    /// `body` and records the raw request bytes. No real host, no port 45976.
    fn http_fixture(
        status: u16,
        reason: &'static str,
        body: impl Into<String>,
    ) -> (SocketAddr, Arc<Mutex<String>>) {
        let body: String = body.into();
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("bind fixture");
        let addr = listener.local_addr().expect("fixture addr");
        let seen = Arc::new(Mutex::new(String::new()));
        let sink = seen.clone();
        std::thread::spawn(move || {
            if let Ok((mut s, _)) = listener.accept() {
                read_request(&mut s, &sink);
                let resp = format!(
                    "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = s.write_all(resp.as_bytes());
                let _ = s.flush();
            }
        });
        (addr, seen)
    }

    /// Read one HTTP/1.1 request (headers then Content-Length bytes) so the
    /// fixture can answer after the body has arrived.
    fn read_request(s: &mut TcpStream, sink: &Arc<Mutex<String>>) {
        let mut raw = Vec::new();
        let mut buf = [0u8; 1024];
        loop {
            let n = match s.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => n,
            };
            raw.extend_from_slice(&buf[..n]);
            let text = String::from_utf8_lossy(&raw).to_string();
            if let Some(head_end) = text.find("\r\n\r\n") {
                let len = text[..head_end]
                    .lines()
                    .find_map(|l| {
                        l.to_ascii_lowercase()
                            .strip_prefix("content-length:")
                            .map(|v| v.trim().to_string())
                    })
                    .and_then(|v| v.parse::<usize>().ok())
                    .unwrap_or(0);
                if raw.len() >= head_end + 4 + len {
                    break;
                }
            }
            if n == 0 {
                break;
            }
        }
        *sink.lock().unwrap() = String::from_utf8_lossy(&raw).to_string();
    }

    const FIXTURE_REPLY: &[u8] = br#"{"ebbtop_discovery":1,"name":"host-lab","agent_version":"0.2.8","nonce":"00112233445566778899aabbccddeeff","port":45976}"#;

    /// A 64-hex token shape, built at run time so no compile-time literal in
    /// this file is a credential-shaped string.
    fn token64() -> String {
        "a1b2c3d4e5f60718".repeat(4)
    }

    #[test]
    fn scan_finds_a_fixture_responder_and_prefills_its_url() {
        let target = responder(FIXTURE_REPLY);
        let cancel = AtomicBool::new(false);
        let found = scan_blocking(&[target], Duration::from_millis(600), 8, &cancel)
            .expect("scan must not error on a quiet segment");
        assert_eq!(
            found.len(),
            1,
            "one responder must produce one row: {found:?}"
        );
        let a = &found[0];
        assert_eq!(a.name, "host-lab");
        assert_eq!(a.agent_version, "0.2.8");
        assert_eq!(a.addr, "127.0.0.1");
        assert_eq!(a.port, 45976);
        assert_eq!(a.url(), "ws://127.0.0.1:45976/ws");
        // The row carries the three facts the picker promises (the app
        // renders them as separate labels; the fields are what it reads).
        assert_eq!(
            (a.name.as_str(), a.agent_version.as_str(), a.host(), a.port),
            ("host-lab", "0.2.8", "127.0.0.1".to_string(), 45976)
        );
    }

    #[test]
    fn scan_ignores_foreign_datagrams_and_oversize_replies() {
        for reply in [
            &br#"{"hello":"world"}"#[..],
            &br#"{"ebbtop_discovery":2,"name":"x","agent_version":"1","nonce":"n"}"#[..],
            &br#"{"ebbtop_discovery":1,"name":"","agent_version":"1","nonce":"n"}"#[..],
        ] {
            let target = responder(reply);
            let cancel = AtomicBool::new(false);
            let found =
                scan_blocking(&[target], Duration::from_millis(350), 8, &cancel).expect("scan");
            assert!(found.is_empty(), "foreign reply listed: {found:?}");
        }
    }

    #[test]
    fn scan_stops_at_the_host_cap() {
        // Two distinct agents (different name and nonce) on loopback: without
        // a cap both are found, so the cap is what bounds the list.
        const SECOND: &[u8] = br#"{"ebbtop_discovery":1,"name":"pi","agent_version":"0.2.8","nonce":"ffeeddccbbaa99887766554433221100","port":45976}"#;
        let a = responder(FIXTURE_REPLY);
        let b = responder(SECOND);
        let cancel = AtomicBool::new(false);
        let both = scan_blocking(&[a, b], Duration::from_millis(600), 8, &cancel).expect("scan");
        assert_eq!(both.len(), 2, "the fixtures must both answer: {both:?}");
        let cancel = AtomicBool::new(false);
        let capped = scan_blocking(&[a, b], Duration::from_millis(600), 1, &cancel).expect("scan");
        assert_eq!(capped.len(), 1, "cap must bound the list: {capped:?}");
    }

    #[test]
    fn scan_is_cancellable_before_the_window_ends() {
        let target = responder(FIXTURE_REPLY);
        let cancel = AtomicBool::new(true);
        let started = Instant::now();
        let found = scan_blocking(&[target], Duration::from_secs(2), 8, &cancel).expect("scan");
        assert!(
            found.is_empty(),
            "a cancelled scan reports nothing: {found:?}"
        );
        assert!(
            started.elapsed() < Duration::from_millis(400),
            "cancel must not wait out the window: {:?}",
            started.elapsed()
        );
    }

    #[test]
    fn a_quiet_segment_returns_an_empty_list_inside_the_window() {
        // A bound socket that never answers: the window, not a hang, ends it.
        let silent = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).expect("bind silent");
        let addr = silent.local_addr().expect("silent addr");
        let cancel = AtomicBool::new(false);
        let started = Instant::now();
        let found = scan_blocking(&[addr], Duration::from_millis(300), 8, &cancel).expect("scan");
        assert!(found.is_empty());
        assert!(
            started.elapsed() < Duration::from_millis(1500),
            "{:?}",
            started.elapsed()
        );
    }

    #[test]
    fn icmp_refused_is_swallowed_only_on_an_extra_target_scan() {
        use std::io::ErrorKind as K;
        assert!(is_swallowed_recv_error(K::WouldBlock, false));
        assert!(is_swallowed_recv_error(K::TimedOut, false));
        assert!(is_swallowed_recv_error(K::ConnectionReset, true));
        assert!(is_swallowed_recv_error(K::ConnectionRefused, true));
        assert!(!is_swallowed_recv_error(K::ConnectionReset, false));
        assert!(!is_swallowed_recv_error(K::InvalidInput, true));
        assert!(!is_swallowed_recv_error(K::PermissionDenied, true));
    }

    #[test]
    fn typed_target_parses_resolves_and_finds_the_fixture_responder() {
        // Full path: text in Discovery -> parse -> resolve -> extra targets.
        let responder_addr = responder(FIXTURE_REPLY);
        let parsed = pairing::parse_probe_targets("127.0.0.1").expect("typed loopback");
        let extra =
            resolve_probe_targets(&parsed, responder_addr.port()).expect("resolve typed target");
        assert_eq!(
            extra,
            vec![SocketAddr::from((
                Ipv4Addr::LOCALHOST,
                responder_addr.port()
            ))]
        );
        let cancel = AtomicBool::new(false);
        let found = scan_blocking_targets(&[], &extra, Duration::from_millis(600), 8, &cancel)
            .expect("extra-target scan must not error");
        assert_eq!(
            found.len(),
            1,
            "typed unicast target must be found: {found:?}"
        );
        assert_eq!(found[0].url(), "ws://127.0.0.1:45976/ws");
    }

    #[test]
    fn merge_extra_targets_prioritises_typed_dedupes_and_caps() {
        let a = SocketAddr::from((Ipv4Addr::new(100, 64, 0, 2), DISCOVERY_PORT));
        let b = SocketAddr::from((Ipv4Addr::new(100, 64, 0, 3), DISCOVERY_PORT));
        let c = SocketAddr::from((Ipv4Addr::new(100, 64, 0, 4), DISCOVERY_PORT));
        // Typed wins its place; the peer duplicate of `a` drops; cap keeps b.
        let merged = merge_extra_targets(vec![a, a], &[a, b, c], 2);
        assert_eq!(merged, vec![a, b]);
    }

    #[test]
    fn extra_scan_tolerates_a_closed_udp_port() {
        // A port nobody listens on: probed as an extra target this must read
        // as "no agent there", never as a scan-stopping error.
        let addr = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0))
            .expect("bind")
            .local_addr()
            .expect("addr");
        let cancel = AtomicBool::new(false);
        let found = scan_blocking_targets(&[], &[addr], Duration::from_millis(400), 8, &cancel)
            .expect("closed extra port must not abort the scan");
        assert!(found.is_empty());
    }

    #[test]
    fn exchange_returns_the_issued_token_from_a_fixture_host() {
        let token = token64();
        let (addr, seen) = http_fixture(
            200,
            "OK",
            format!(
                r#"{{"token":"{token}","host":"host-lab","agent_version":"0.2.8","nonce":"n","scope":"read_only"}}"#
            ),
        );
        let url = format!("http://{addr}/pair");
        let out = exchange_blocking(&url, "123456", Some("wizard".into()), "fallback")
            .expect("fixture must pair");
        assert_eq!(out.host, "host-lab");
        assert_eq!(out.scope, "read_only");
        assert_eq!(out.token, token);

        // The code travelled in the JSON body, never in the request line or a
        // query string, and the body is the contract's shape.
        let req = seen.lock().unwrap().clone();
        let (head, body) = req.split_once("\r\n\r\n").expect("request head");
        assert!(
            head.starts_with("POST /pair HTTP/1.1"),
            "wrong request: {head}"
        );
        assert!(
            !head.to_ascii_lowercase().contains("code="),
            "code in the URL: {head}"
        );
        assert!(
            body.contains(r#""code":"123456""#),
            "code missing from the body: {body}"
        );
        assert!(
            body.contains(r#""label":"wizard""#),
            "label missing: {body}"
        );
        let parsed: PairRequest = serde_json::from_str(body.trim()).expect("body is a PairRequest");
        assert_eq!(parsed.code, "123456");
    }

    #[test]
    fn exchange_classifies_each_refusal_class() {
        for (status, reason, body, want) in [
            (
                404u16,
                "Not Found",
                "no pending pairing code",
                pairing::PairFailure::NoPendingCode,
            ),
            (
                403,
                "Forbidden",
                "invalid pairing code",
                pairing::PairFailure::InvalidCode,
            ),
            (
                403,
                "Forbidden",
                "pairing code expired",
                pairing::PairFailure::ExpiredCode,
            ),
            (
                429,
                "Too Many Requests",
                "too many attempts from this address for this pairing code",
                pairing::PairFailure::LockedOut,
            ),
            (
                429,
                "Too Many Requests",
                "too many pair requests; slow down",
                pairing::PairFailure::RateLimited,
            ),
            (
                400,
                "Bad Request",
                "bad pair request",
                pairing::PairFailure::BadRequest,
            ),
            (
                500,
                "Internal Server Error",
                "boom",
                pairing::PairFailure::Ambiguous,
            ),
        ] {
            let (addr, _seen) = http_fixture(status, reason, body);
            let url = format!("http://{addr}/pair");
            let e = exchange_blocking(&url, "123456", None, "n").expect_err("refusal expected");
            assert_eq!(
                e.kind, want,
                "status {status} body {body:?} classified wrong: {e:?}"
            );
            assert!(
                !e.detail.contains("123456"),
                "code echoed in the detail: {}",
                e.detail
            );
            assert!(
                !e.log_line().contains("123456"),
                "code in the log line: {}",
                e.log_line()
            );
            // Every class renders an actionable pair of lines.
            assert!(e.headline().len() > 5, "no headline: {e:?}");
            assert!(e.next_action().len() > 40, "no next action: {e:?}");
        }
    }

    #[test]
    fn exchange_refuses_an_unreachable_host_without_leaking_the_code() {
        // A port nobody listens on: the fixture is a closed one.
        let addr = {
            let l = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("bind");
            let a = l.local_addr().expect("addr");
            drop(l);
            a
        };
        let url = format!("http://{addr}/pair");
        let e = exchange_blocking(&url, "987654", None, "n").expect_err("closed port must fail");
        assert_eq!(e.kind, pairing::PairFailure::Unreachable, "got {e:?}");
        assert!(!e.detail.contains("987654"), "code leaked: {}", e.detail);
    }

    #[test]
    fn a_malformed_code_never_reaches_the_network() {
        let mut p = Pairing::for_address("h", "ws://127.0.0.1:1/ws");
        p.code = "12345".into();
        p.start();
        assert!(!p.busy, "a short code must not start an exchange");
        assert!(
            p.msg.as_deref().unwrap_or("").contains("6 digits"),
            "{:?}",
            p.msg
        );
        assert!(p.error.is_none());
        // A bad address is refused the same way, before any socket.
        let mut p = Pairing::for_address("h", "http://h/ws");
        p.code = "123456".into();
        p.start();
        assert!(!p.busy);
        // The sentence around the detail is composed at draw time in the active
        // locale (`msg_key`); the stored detail stays the canonical core text.
        assert_eq!(
            p.msg_key,
            Some(Key::PairAddrBad),
            "the refusal must name the address"
        );
        assert!(
            p.msg.as_deref().unwrap_or("").contains("bad URL"),
            "{:?}",
            p.msg
        );
    }

    #[test]
    fn a_finished_exchange_hands_back_the_outcome_once() {
        let (addr, _seen) = http_fixture(
            200,
            "OK",
            r#"{"token":"tok","host":"h","agent_version":"0.2.8","scope":"read_only"}"#,
        );
        let mut p = Pairing::for_address("h", &format!("ws://{addr}/ws"));
        p.code = "123456".into();
        p.start();
        assert!(p.busy);
        let out = loop {
            if let Some(o) = p.poll() {
                break o;
            }
            std::thread::sleep(Duration::from_millis(20));
        };
        assert_eq!(out.token, "tok");
        assert!(!p.busy);
        assert!(p.poll().is_none(), "the outcome must be delivered once");
    }

    /// A finished scan with no answers is the first screen a new user sees.
    /// It must teach the manual path in every locale and at both sizes.
    #[test]
    fn zero_result_state_coaches_all_three_locales() {
        use egui_kittest::kittest::Queryable;

        for size in [(960.0, 1040.0), (640.0, 520.0)] {
            for loc in Locale::ALL {
                let mut d = Discovery {
                    finished: true,
                    ..Default::default()
                };
                let mut harness = egui_kittest::Harness::builder()
                    .with_size(egui::vec2(size.0, size.1))
                    .build_ui(move |ui| {
                        l10n::install_fonts(ui.ctx(), loc);
                        let _ = d.draw(ui, loc);
                    });
                harness.step();
                harness.get_by_label(PAIR_COMMAND);
                harness.get_by_label(l10n::text(loc, Key::CoachRunOnHost));
                harness.get_by_label(l10n::text(loc, Key::BtnCopyPairCommand));
                harness.get_by_label(l10n::text(loc, Key::CoachCauseSegment));
                harness.get_by_label(l10n::text(loc, Key::CoachCauseFirewall));
                harness.get_by_label(l10n::text(loc, Key::CoachCauseInstall));
                harness.get_by_label(l10n::text(loc, Key::CoachManualOk));
                // The typed-target field is there to be used, labelled (the
                // visible label and the field's accessible name share the
                // text, as on the pairing-code field, so query all).
                assert!(
                    harness
                        .get_all_by_label(l10n::text(loc, Key::LabelProbeTarget))
                        .count()
                        >= 1
                );
            }
        }
    }
}
