//! Pushed agent upgrade: the client half (spec: agent/client lockstep design,
//! sections 5.4, 5.5 and 7).
//!
//! The operator clicks once in Settings > Connection. This module then decides
//! whether a push is allowed at all, downloads the host's package through the
//! updater's verified path, posts it to `POST /agent-upgrade` on the agent's
//! existing port, and maps the agent's answer onto the five client states:
//! `confirmed`, `restarted_on_previous`, `unsupported`, `failed`, plus
//! idle/in-flight. The states are named for what the client can observe: the
//! installer's own `result=` line is published in the host's journal, never on
//! the wire, so the client never claims to know it.
//!
//! Everything here is presentation plus one decision — the host-side work
//! (staging, hashing, probing, swapping, rolling back) belongs to the agent and
//! to the installer it already ships. The two rules this module must not
//! violate:
//!
//! * nothing is sent unless the package was verified locally against the
//!   release `SHA256SUMS` (`update::download_verified_hash`, the same path the
//!   client updater uses), and
//! * a refusal that will not change in this session (`403` flag off, `403`
//!   read-only scope, `404` no endpoint, `501` platform) is never retried.
//!
//! The pure half (`plan`, `classify`, `AgentUpgrade`) is tested without any
//! network; [`start`] is the thin blocking worker that runs on its own thread.

use std::sync::mpsc;
use std::time::Duration;

use ebbtop_core::client;
use ebbtop_core::update::{SUMS_ASSET, agent_push_asset};

use crate::version;

/// Path of the route, beside `GET /ws` on the agent's existing port.
pub const ENDPOINT: &str = "/agent-upgrade";
/// The first agent release that answers the route. An older agent answers
/// `404`, and the client shows the notice instead of asking.
pub const ENDPOINT_MIN_VERSION: &str = "0.5.1";
/// The host platform 0.5.1 pushes to. There is no platform field on the wire
/// and the only published x86_64 agent package is the Linux one; a host that
/// is not Linux refuses the push itself (`501 unsupported platform`), which
/// lands in `unsupported`, so a wrong guess here costs one refusal and never a
/// wrong binary.
pub const PUSH_PLATFORM: &str = "linux";
/// How long the client watches a restarted host before calling the push
/// failed. The agent answers before it stops, so the window covers a service
/// restart, the installer's probes and a restart on the previous version.
pub const WATCH_WINDOW: Duration = Duration::from_secs(180);
/// Header names from section 5.1.
pub const TARGET_VERSION_HEADER: &str = "X-Ebbtop-Target-Version";
pub const SHA256_HEADER: &str = "X-Ebbtop-Sha256";

/// What the client should do before anything is downloaded or sent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Plan {
    /// The host can take a pushed package.
    Push { asset: &'static str },
    /// Show the notice: the reason is logged, never a substitute for one.
    Notice { reason: String },
}

/// Decide whether this host can take a pushed upgrade (section 5.4 step 1).
///
/// `agent` is the host's reported `agent_version`, `target` the newest release
/// tag the updater fetched, `arch` the host's additive metrics field. A host
/// whose agent predates the endpoint is never asked (it would answer `404`), an
/// agent this client cannot parse is never assumed old, and a host that does
/// not report its architecture gets the notice rather than a guessed package.
pub fn plan(agent: Option<&str>, target: &str, arch: Option<&str>) -> Plan {
    let Some(agent) = agent.map(str::trim).filter(|a| !a.is_empty()) else {
        return Plan::Notice {
            reason: "host reports no agent version".into(),
        };
    };
    // Stable-only, exactly as the agent enforces it (C4): two to four numeric
    // components, no pre-release. A pre-release tag is refused here, before a
    // download, instead of being attempted and refused on the wire as `400`.
    let Some(agent_stable) = version::stable_target(agent) else {
        return Plan::Notice {
            reason: format!("agent version {agent:?} is outside the stable vX.Y.Z domain"),
        };
    };
    let Some(target_stable) = version::stable_target(target) else {
        return Plan::Notice {
            reason: format!("release target {target:?} is outside the stable vX.Y.Z domain"),
        };
    };
    if !version::stable_agent_behind(&agent_stable, &target_stable) {
        return Plan::Notice {
            reason: format!("agent {agent} is already at {target}"),
        };
    }
    // The endpoint arrived in 0.5.1; an older agent has no route to answer.
    if version::stable_agent_behind(&agent_stable, ENDPOINT_MIN_VERSION) {
        return Plan::Notice {
            reason: format!("agent {agent} predates the upgrade endpoint ({ENDPOINT_MIN_VERSION})"),
        };
    }
    let Some(arch) = arch.map(str::trim).filter(|a| !a.is_empty()) else {
        return Plan::Notice {
            reason: "host reports no architecture".into(),
        };
    };
    match agent_push_asset(PUSH_PLATFORM, arch) {
        Some(asset) => Plan::Push { asset },
        None => Plan::Notice {
            reason: format!("no agent package for {PUSH_PLATFORM}/{arch}"),
        },
    }
}

/// Immutable identity of the host an observation belongs to: the source's
/// stored name and address. A source edited in place is a different host, and
/// two sources that differ in either field are never each other.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceId {
    name: String,
    url: String,
}

impl SourceId {
    pub fn new(name: &str, url: &str) -> Self {
        Self {
            name: name.trim().to_string(),
            url: url.trim().to_string(),
        }
    }

    pub fn name(&self) -> &str {
        &self.name
    }
}

/// One selection epoch: which host, and the generation the selection was made
/// under. Every reply, metric frame and reconnect is checked against this
/// pair, so switching away and back cannot resurrect an earlier attempt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Selection {
    pub source: SourceId,
    pub generation: u64,
}

/// The agent's answer, reduced to what the client acts on (section 5.5).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reply {
    /// `202` with a clean body: the package was accepted and the deferred unit
    /// start ran. A body that does not complete cleanly is never this.
    Accepted,
    /// A refusal that does not change in this session: flag off, read-only
    /// scope, no endpoint on the agent, unsupported platform. Never retried.
    Unsupported { reason: String },
    /// Anything else: transport, hash, and a `4xx`/`5xx` with a named reason.
    Failed { reason: String },
}

/// Map a response to the client's view of it.
///
/// The named refusals are exactly the ones that say something permanent about
/// this host or this credential, so they land in `Unsupported`; everything the
/// operator could retry (or that a transient fault produced) lands in `Failed`.
/// The agent's own reason text wins when it sends one, because it is more
/// specific than any string here.
pub fn classify(status: u16, body: &str) -> Reply {
    let body = body.trim();
    let named = |fallback: &str| {
        if body.is_empty() {
            fallback.to_string()
        } else {
            body.to_string()
        }
    };
    match status {
        202 => Reply::Accepted,
        // 403 flag off / read-only scope, 404 no endpoint, 501 platform or
        // manager: all permanent for this host and credential, so sticky.
        403 | 404 | 501 => Reply::Unsupported {
            reason: named(match status {
                403 => "remote upgrade disabled",
                404 => "agent has no upgrade endpoint",
                _ => "unsupported platform or manager",
            }),
        },
        _ => Reply::Failed {
            reason: format!("{status}: {}", named("no reason given")),
        },
    }
}

/// The five client states from the spec, plus idle and in-flight.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum Phase {
    /// Nothing in flight; the notice (if any) is the only surface.
    #[default]
    Idle,
    /// The verified download or the POST is in flight.
    InFlight {
        from: String,
        target: String,
        /// The host's per-boot nonce at admission (not at reply time).
        boot_nonce: Option<String>,
    },
    /// `202`: the agent is restarting. The client is watching it.
    Upgrading {
        from: String,
        target: String,
        /// The host's per-boot nonce before the push, captured at admission.
        boot_nonce: Option<String>,
        started_ms: u64,
    },
    /// `confirmed`: the host reports the target version.
    Confirmed { from: String, to: String },
    /// `restarted_on_previous`: the host's boot nonce changed and it still
    /// reports the old version — a restart that kept the previous build. This
    /// is what the client can observe; the installer's own `result=` line
    /// never reaches the wire, so the state names the observation, not the
    /// installer's outcome.
    RestartedOnPrevious { from: String, target: String },
    /// `unsupported`: the host or the credential refused the route.
    Unsupported { reason: String },
    /// `failed`: transport, hash, a named `4xx`/`5xx`, a `202` whose body did
    /// not end cleanly, or no confirmation in the watch window.
    Failed { reason: String },
}

/// The push state machine, plus the one fact that outlives a single attempt:
/// which selections answered `unsupported` this session.
///
/// Every piece of state belongs to a [`Selection`]. The state machine refuses
/// to start before one is selected, and the application only feeds it frames
/// and replies whose selection matches the one that admitted them, so no
/// observation made on host A can move, confirm, restart-on-previous or refuse
/// host B. Refusals are keyed by the whole selection, so an earlier
/// generation's refusal of a host cannot suppress a fresh attempt after the
/// operator re-selects that host.
#[derive(Debug, Default)]
pub struct AgentUpgrade {
    /// The host and generation this state machine belongs to.
    selection: Option<Selection>,
    phase: Phase,
    /// Sticky for the session, per (host, generation). A refusal from A is
    /// remembered for exactly the epoch that earned it and never suppresses
    /// another host or a later generation of the same host.
    refusals: Vec<(Selection, String)>,
}

impl AgentUpgrade {
    pub fn phase(&self) -> &Phase {
        &self.phase
    }

    /// The selection this state machine is bound to.
    pub fn selection(&self) -> Option<&Selection> {
        self.selection.as_ref()
    }

    /// Point the state machine at the host selected under `generation`.
    ///
    /// A different host, or the same host re-selected under a new generation,
    /// drops any in-flight attempt: its reply is no longer this epoch's. The
    /// sticky refusal of exactly this (host, generation) is restored, so the
    /// same generation keeps its no-retry rule while a re-selected host under
    /// a new generation is a fresh attempt.
    pub fn select(&mut self, source: SourceId, generation: u64) {
        let selection = Selection { source, generation };
        if self.selection.as_ref() == Some(&selection) {
            return;
        }
        let phase = match self.refusal_for(&selection) {
            Some(reason) => Phase::Unsupported {
                reason: reason.to_string(),
            },
            None => Phase::Idle,
        };
        self.phase = phase;
        self.selection = Some(selection);
    }

    /// Drop the selection: no host is active, so nothing may be pushed or
    /// observed. Sticky refusals stay with their selections.
    pub fn deselect(&mut self) {
        self.selection = None;
        self.phase = Phase::Idle;
    }

    /// The sticky refusal of exactly this selection, if it refused.
    pub fn refusal_for(&self, selection: &Selection) -> Option<&str> {
        self.refusals
            .iter()
            .find(|(s, _)| s == selection)
            .map(|(_, r)| r.as_str())
    }

    /// Record a refusal against the selection it came from (host and
    /// generation). If that selection is the one selected now, the surface
    /// moves to `unsupported` at once; a refusal for another selection is
    /// stored without touching the selected host's phase.
    pub fn record_refusal(&mut self, selection: Selection, reason: String) {
        let is_current = self.selection.as_ref() == Some(&selection);
        match self.refusals.iter_mut().find(|(s, _)| *s == selection) {
            Some(slot) => slot.1 = reason.clone(),
            None => self.refusals.push((selection, reason.clone())),
        }
        if is_current {
            self.phase = Phase::Unsupported { reason };
        }
    }

    /// True while nothing is in flight and this selection has never refused.
    pub fn can_push(&self) -> bool {
        let Some(selection) = &self.selection else {
            return false;
        };
        self.refusal_for(selection).is_none()
            && matches!(
                self.phase,
                Phase::Idle
                    | Phase::Confirmed { .. }
                    | Phase::RestartedOnPrevious { .. }
                    | Phase::Failed { .. }
            )
    }

    /// The sticky refusal of the selected host, if it answered `unsupported`.
    #[cfg(test)]
    pub fn unsupported_reason(&self) -> Option<&str> {
        self.selection.as_ref().and_then(|s| self.refusal_for(s))
    }

    /// Mark the attempt in flight, capturing the host's per-boot nonce at
    /// admission (section 5.4 step 4). Returns false when a request must not be
    /// made: no selection, one is already running, or the host refused earlier
    /// this session.
    pub fn begin(&mut self, from: &str, target: &str, boot_nonce: Option<&str>) -> bool {
        if !self.can_push() {
            return false;
        }
        self.phase = Phase::InFlight {
            from: from.trim().to_string(),
            target: target.trim().to_string(),
            boot_nonce: boot_nonce
                .map(str::trim)
                .filter(|n| !n.is_empty())
                .map(str::to_string),
        };
        true
    }

    /// The agent answered the attempt this state machine is bound to.
    pub fn replied(&mut self, reply: Reply, now_ms: u64) {
        match reply {
            Reply::Accepted => {
                if let Phase::InFlight {
                    from,
                    target,
                    boot_nonce,
                } = &self.phase
                {
                    self.phase = Phase::Upgrading {
                        from: from.clone(),
                        target: target.clone(),
                        // The nonce captured at admission, never one read when
                        // the reply happened to arrive.
                        boot_nonce: boot_nonce.clone(),
                        started_ms: now_ms,
                    };
                }
            }
            Reply::Unsupported { reason } => match self.selection.clone() {
                Some(selection) => self.record_refusal(selection, reason),
                None => self.phase = Phase::Unsupported { reason },
            },
            Reply::Failed { reason } => self.phase = Phase::Failed { reason },
        }
    }

    /// A local failure before any reply (transport, sums, hash, thread).
    pub fn fail(&mut self, reason: impl Into<String>) {
        self.phase = Phase::Failed {
            reason: reason.into(),
        };
    }

    /// One frame of watching a host that accepted a push. Returns true when
    /// the phase changed.
    ///
    /// `confirmed`: the host reports the target version after a clean `202`
    /// body. `restarted_on_previous`: the per-boot nonce changed AND the agent
    /// still reports the old version — a restart that kept the previous build,
    /// which is what the client can observe (the installer's own result is in
    /// the host's journal, never on the wire). A changed nonce on any other
    /// build is not that state. The watch window ends in `failed` rather than
    /// waiting for ever.
    pub fn observe(&mut self, agent: Option<&str>, boot_nonce: Option<&str>, now_ms: u64) -> bool {
        let Phase::Upgrading {
            from,
            target,
            boot_nonce: before,
            started_ms,
        } = &self.phase
        else {
            return false;
        };
        let (from, target, before, started) =
            (from.clone(), target.clone(), before.clone(), *started_ms);
        if let Some(agent) = agent.map(str::trim).filter(|a| !a.is_empty()) {
            if version::same_version(agent, &target) {
                self.phase = Phase::Confirmed {
                    from,
                    to: agent.to_string(),
                };
                return true;
            }
            // A restart that kept the previous version: the nonce is the
            // signal, not the clock. Both sides must be readable before
            // "changed" means anything; an agent that reports no nonce keeps
            // waiting.
            let restarted = match (boot_nonce.map(str::trim), before.as_deref()) {
                (Some(now), Some(then)) => now != then,
                _ => false,
            };
            if restarted && version::same_version(agent, &from) {
                self.phase = Phase::RestartedOnPrevious { from, target };
                return true;
            }
        }
        if now_ms.saturating_sub(started) >= WATCH_WINDOW.as_millis() as u64 {
            self.phase = Phase::Failed {
                reason: format!(
                    "no confirmation from {target} within {} s",
                    WATCH_WINDOW.as_secs()
                ),
            };
            return true;
        }
        false
    }
}

/// The route's URL for a source address (`ws://host:45976/ws` -> `http://…/agent-upgrade`).
///
/// Reuses the client's own address normalization, so a bare hostname works the
/// same way it does for the session, and rebuilds the URL from the scheme and
/// the authority alone: no stored path, and above all no token from a query
/// string, can reach the upgrade request. `None` when the stored address is not
/// a `ws://`/`wss://` URL this build can normalize.
pub fn upgrade_url(source_url: &str) -> Option<String> {
    let normalized = client::normalize_base_url(source_url).ok()?;
    let (scheme, rest) = if let Some(rest) = normalized.strip_prefix("ws://") {
        ("http", rest)
    } else {
        ("https", normalized.strip_prefix("wss://")?)
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    if authority.is_empty() {
        return None;
    }
    Some(format!("{scheme}://{authority}{ENDPOINT}"))
}

/// Download URL of `asset` in the release `target` names. The tag is
/// normalized first, so a hostile tag cannot smuggle a path segment in.
pub fn release_asset_url(target: &str, asset: &str) -> Option<String> {
    let tag = tag_for_url(target)?;
    Some(format!(
        "https://github.com/Ebbwater/ebbtop/releases/download/{tag}/{asset}"
    ))
}

/// `SHA256SUMS` of the release `target` names.
pub fn release_sums_url(target: &str) -> Option<String> {
    release_asset_url(target, SUMS_ASSET)
}

/// Release tag for a URL: the normalized `vX.Y.Z` form, or `None` when the
/// target is outside the stable release domain this build may fetch from.
fn tag_for_url(target: &str) -> Option<String> {
    version::stable_target(target)
}

/// Version header value: the target without the `v` the tag carries
/// (`X-Ebbtop-Target-Version: 0.5.1`). Stable-only, exactly as the agent's
/// `normalize_version` requires; anything else is refused before a request.
pub fn header_version(target: &str) -> Option<String> {
    Some(
        version::stable_target(target)?
            .trim_start_matches('v')
            .to_string(),
    )
}

/// The disposition of a response whose status arrived but whose body did not
/// end cleanly (section 5.1).
///
/// The agent answers `202` from a stream that carries the JSON first and the
/// deferred unit start second: a start failure ends that body with an error
/// instead of the clean end, so a `202` whose body errors or stops after the
/// JSON chunk means the unit did not start. That is the retryable `failed`
/// disposition, never `confirmed`. The status-only refusals (`403`, `404`,
/// `501`) are complete answers even with an unreadable body, so they keep
/// their sticky classification.
fn body_ended_early(status: u16, why: &str) -> Reply {
    if matches!(status, 403 | 404 | 501) {
        classify(status, "")
    } else {
        Reply::Failed {
            reason: format!("{status}: agent upgrade response body did not end cleanly: {why}"),
        }
    }
}

/// POST the verified package. Blocking: call on the worker thread only.
///
/// Errors never contain the token or the URL's query (there is none).
pub fn post_package(
    url: &str,
    token: &str,
    target: &str,
    sha256: &str,
    package: &[u8],
) -> Result<Reply, String> {
    use reqwest::header::{AUTHORIZATION, CONTENT_TYPE};
    let version =
        header_version(target).ok_or_else(|| format!("unreadable release target {target:?}"))?;
    let client = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(120))
        .user_agent(format!("ebbtop/{}", version::current_version()))
        .build()
        .map_err(|e| e.to_string())?;
    let resp = client
        .post(url)
        .header(AUTHORIZATION, format!("Bearer {token}"))
        .header(TARGET_VERSION_HEADER, version)
        .header(SHA256_HEADER, sha256)
        .header(CONTENT_TYPE, "application/octet-stream")
        .body(package.to_vec())
        .send()
        .map_err(|e| format!("agent upgrade request failed: {e}"))?;
    let status = resp.status().as_u16();
    // The 202 body carries the deferred start's own result: it must be read to
    // its clean end before the answer counts. A read error here is the agent's
    // post-reply start failure (or a body that stopped after the JSON chunk),
    // and it can never be promoted to `Accepted`.
    match resp.text() {
        Ok(body) => Ok(classify(status, &body)),
        Err(e) => Ok(body_ended_early(status, &e.to_string())),
    }
}

/// Run the whole sequence on a worker thread: verified download against the
/// release `SHA256SUMS`, then the POST. The reply (or the local failure) comes
/// back on the channel; nothing here touches the UI state.
///
/// `Err` means the thread could not start, so nothing will ever arrive on the
/// channel: the caller must fail the attempt rather than wait out the window.
pub fn start(
    source_url: String,
    token: String,
    target: String,
    asset: &'static str,
    tx: mpsc::Sender<Result<Reply, String>>,
) -> Result<(), String> {
    std::thread::Builder::new()
        .name("ebbtop-agent-upgrade".into())
        .spawn(move || {
            let _ = tx.send(run(&source_url, &token, &target, asset));
        })
        .map(|_| ())
        .map_err(|e| format!("could not start the upgrade thread: {e}"))
}

/// Blocking body of [`start`], separated so it can be reasoned about (and
/// exercised against a fake release) without a thread.
pub fn run(
    source_url: &str,
    token: &str,
    target: &str,
    asset: &'static str,
) -> Result<Reply, String> {
    let url = release_asset_url(target, asset)
        .ok_or_else(|| format!("unreadable release target {target:?}"))?;
    let sums =
        release_sums_url(target).ok_or_else(|| format!("unreadable release target {target:?}"))?;
    let endpoint = upgrade_url(source_url)
        .ok_or_else(|| format!("cannot derive the upgrade URL from {source_url:?}"))?;
    run_with_urls(&endpoint, token, target, asset, &url, &sums)
}

/// [`run`] with the two release URLs supplied, so the verified-buffer handoff
/// can be driven against a local fake release in tests. The bytes posted are
/// exactly the buffer whose SHA-256 matched the trusted `SHA256SUMS` line: the
/// download returns the buffer and its digest from one pass, and the request
/// body is that buffer (C1). No pathname is reopened between the check and the
/// POST, and no shared, predictable temp path is involved.
pub fn run_with_urls(
    endpoint: &str,
    token: &str,
    target: &str,
    asset: &'static str,
    asset_url: &str,
    sums_url: &str,
) -> Result<Reply, String> {
    // The same verified path the client updater uses: one hasher, one
    // SHA256SUMS parse, one download implementation.
    let (progress, _rx) = mpsc::channel();
    let (package, sha256) =
        crate::update::download_verified_buffer(asset_url, sums_url, asset, &progress)?;
    post_package(endpoint, token, target, &sha256, &package)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ebbtop_core::update::AGENT_LINUX_X86_64_ASSET;

    fn source_a() -> SourceId {
        SourceId::new("host-a", "ws://host-a:45976/ws")
    }

    fn source_b() -> SourceId {
        SourceId::new("host-b", "ws://host-b:45976/ws")
    }

    /// A state machine bound to host A under generation 1.
    fn bound_a() -> AgentUpgrade {
        let mut up = AgentUpgrade::default();
        up.select(source_a(), 1);
        up
    }

    #[test]
    fn idle_is_the_starting_state_and_a_push_is_allowed() {
        // Unbound state cannot act: an observation must belong to a host.
        let mut unbound = AgentUpgrade::default();
        assert_eq!(unbound.phase(), &Phase::Idle);
        assert!(!unbound.can_push(), "no host selected yet");
        assert!(!unbound.begin("0.4.4", "v0.5.1", Some("nonce-a")));

        let mut up = bound_a();
        assert_eq!(up.phase(), &Phase::Idle);
        assert!(up.can_push());
        assert_eq!(up.unsupported_reason(), None);
        assert!(up.begin("0.4.4", "v0.5.1", Some("nonce-a")));
        // One request at a time.
        assert!(!up.begin("0.4.4", "v0.5.1", Some("nonce-a")));
        assert_eq!(
            up.phase(),
            &Phase::InFlight {
                from: "0.4.4".into(),
                target: "v0.5.1".into(),
                boot_nonce: Some("nonce-a".into()),
            }
        );
    }

    #[test]
    fn a_202_moves_to_upgrading_and_the_target_version_confirms_it() {
        let mut up = bound_a();
        assert!(up.begin("0.4.4", "v0.5.1", Some("nonce-a")));
        up.replied(classify(202, ""), 1_000);
        assert_eq!(
            up.phase(),
            &Phase::Upgrading {
                from: "0.4.4".into(),
                target: "v0.5.1".into(),
                boot_nonce: Some("nonce-a".into()),
                started_ms: 1_000,
            }
        );
        // Still the old agent, same boot: a slow upgrade, not a restart on
        // the previous version.
        assert!(!up.observe(Some("0.4.4"), Some("nonce-a"), 2_000));
        // The host comes back on the target version.
        assert!(up.observe(Some("0.5.1"), Some("nonce-b"), 3_000));
        assert_eq!(
            up.phase(),
            &Phase::Confirmed {
                from: "0.4.4".into(),
                to: "0.5.1".into()
            }
        );
        // A confirmed host may be pushed again later (a newer target).
        assert!(up.can_push());
    }

    /// C2: the baseline nonce is the one captured at admission. `replied` has
    /// no nonce parameter at all, so a metric frame that arrives while the POST
    /// is in flight (or just before the reply is drained) cannot become the
    /// restart baseline.
    #[test]
    fn the_baseline_nonce_is_captured_at_admission() {
        let mut up = bound_a();
        assert!(up.begin("0.4.4", "v0.5.1", Some("nonce-admit")));
        up.replied(classify(202, ""), 1_000);
        match up.phase() {
            Phase::Upgrading { boot_nonce, .. } => {
                assert_eq!(boot_nonce.as_deref(), Some("nonce-admit"))
            }
            other => panic!("expected upgrading, got {other:?}"),
        }
    }

    #[test]
    fn a_changed_boot_nonce_with_the_old_version_is_a_restart_on_previous() {
        let mut up = bound_a();
        assert!(up.begin("0.4.4", "v0.5.1", Some("nonce-a")));
        up.replied(classify(202, ""), 1_000);
        // The restarted host reports the old build under a new nonce: the
        // host restarted on the previous version, so the installer's journal
        // is the next step.
        assert!(up.observe(Some("0.4.4"), Some("nonce-b"), 5_000));
        assert_eq!(
            up.phase(),
            &Phase::RestartedOnPrevious {
                from: "0.4.4".into(),
                target: "v0.5.1".into()
            }
        );
    }

    /// C2: `restarted_on_previous` requires the old version, not merely a
    /// changed nonce. A host that restarts on some third build is still being
    /// watched.
    #[test]
    fn a_changed_nonce_on_a_third_version_is_not_a_restart_on_previous() {
        let mut up = bound_a();
        assert!(up.begin("0.5.1", "v0.5.2", Some("nonce-a")));
        up.replied(classify(202, ""), 1_000);
        assert!(
            !up.observe(Some("0.5.0"), Some("nonce-b"), 5_000),
            "a third version was treated as a restart on the previous version"
        );
        assert!(matches!(up.phase(), Phase::Upgrading { .. }));
        // The old version under the new nonce is the observable state.
        assert!(up.observe(Some("0.5.1"), Some("nonce-b"), 6_000));
        assert!(matches!(up.phase(), Phase::RestartedOnPrevious { .. }));
    }

    #[test]
    fn a_silent_host_fails_when_the_watch_window_ends() {
        let mut up = bound_a();
        assert!(up.begin("0.4.4", "v0.5.1", Some("nonce-a")));
        up.replied(classify(202, ""), 1_000);
        let window = WATCH_WINDOW.as_millis() as u64;
        assert!(!up.observe(Some("0.4.4"), Some("nonce-a"), 1_000 + window - 1));
        assert!(up.observe(Some("0.4.4"), Some("nonce-a"), 1_000 + window));
        assert!(matches!(up.phase(), Phase::Failed { .. }));
    }

    #[test]
    fn a_refused_reply_is_a_sticky_unsupported() {
        for (status, body) in [
            (403, "remote upgrade disabled"),
            (403, "read-only token scope"),
            (404, ""),
            (501, "unsupported platform"),
            (501, "unsupported manager"),
        ] {
            let mut up = bound_a();
            assert!(up.begin("0.4.4", "v0.5.1", Some("nonce-a")));
            up.replied(classify(status, body), 1_000);
            assert!(
                matches!(up.phase(), Phase::Unsupported { .. }),
                "{status} {body:?} must be unsupported"
            );
            assert!(up.unsupported_reason().is_some(), "{status} {body:?}");
            assert!(!up.can_push(), "{status} {body:?} must not be retried");
            assert!(
                !up.begin("0.4.4", "v0.5.1", Some("nonce-a")),
                "{status} {body:?} started a second request"
            );
        }
    }

    /// The corrected reply contract: a user manager that refuses the transient
    /// unit answers `501` and is unsupported (fall back to the notice); an
    /// operational start failure stays `500` and retryable.
    #[test]
    fn a_manager_refusal_501_is_sticky_and_500_stays_retryable() {
        let mut up = bound_a();
        assert!(up.begin("0.5.1", "v0.5.2", Some("nonce-a")));
        up.replied(classify(501, "unsupported manager"), 1_000);
        assert_eq!(
            up.phase(),
            &Phase::Unsupported {
                reason: "unsupported manager".into()
            }
        );
        assert!(!up.can_push(), "501 must not be retried");

        let mut up = bound_a();
        assert!(up.begin("0.5.1", "v0.5.2", Some("nonce-a")));
        up.replied(classify(500, "upgrade unit did not start"), 1_000);
        assert_eq!(
            up.phase(),
            &Phase::Failed {
                reason: "500: upgrade unit did not start".into()
            }
        );
        assert!(up.can_push(), "500 is an operational failure and retryable");
    }

    #[test]
    fn a_failed_reply_names_the_reason_and_may_be_retried() {
        let mut up = bound_a();
        assert!(up.begin("0.4.4", "v0.5.1", Some("nonce-a")));
        up.replied(classify(500, "staging failed"), 1_000);
        assert_eq!(
            up.phase(),
            &Phase::Failed {
                reason: "500: staging failed".into()
            }
        );
        assert!(up.can_push(), "a transient failure may be retried");
        // A local failure (transport, hash) lands the same way.
        let mut up = bound_a();
        assert!(up.begin("0.4.4", "v0.5.1", Some("nonce-a")));
        up.fail("hash mismatch for ebbtop-agent-linux-x86_64.tar.gz");
        assert!(matches!(up.phase(), Phase::Failed { .. }));
    }

    /// The card's no-retry rule, stated as its own case: the first `404` (an
    /// agent from before 0.5.1) ends the push for the session.
    #[test]
    fn a_404_is_never_retried_in_the_session() {
        let mut up = bound_a();
        assert!(up.begin("0.5.0", "v0.5.1", Some("nonce-a")));
        up.replied(classify(404, ""), 1_000);
        assert_eq!(
            up.phase(),
            &Phase::Unsupported {
                reason: "agent has no upgrade endpoint".into()
            }
        );
        assert!(!up.can_push());
        assert!(!up.begin("0.5.0", "v0.5.1", Some("nonce-a")));
        assert_eq!(
            up.unsupported_reason(),
            Some("agent has no upgrade endpoint")
        );
        // A newer target does not clear it either: the host has no route.
        assert!(!up.begin("0.5.0", "v0.6.0", Some("nonce-a")));
    }

    /// C2: every observation belongs to a selection. Leaving A for B drops the
    /// in-flight attempt and a refusal stays with the exact selection that
    /// earned it; returning to the same selection (same generation) finds it.
    #[test]
    fn a_selection_generation_binds_the_attempt_and_keeps_refusals_per_selection() {
        let mut up = bound_a();
        assert!(up.begin("0.4.4", "v0.5.1", Some("nonce-a")));
        // Switch to B while A's push is pending.
        up.select(source_b(), 2);
        assert_eq!(up.phase(), &Phase::Idle, "A's attempt followed B");
        assert!(up.can_push());
        // A's late 404 is recorded against A's generation and never touches B.
        up.record_refusal(
            Selection {
                source: source_a(),
                generation: 1,
            },
            "agent has no upgrade endpoint".into(),
        );
        assert_eq!(up.phase(), &Phase::Idle);
        assert!(up.can_push(), "A's 404 suppressed B");
        // Back to A under the same generation: the refusal is restored.
        up.select(source_a(), 1);
        assert_eq!(
            up.phase(),
            &Phase::Unsupported {
                reason: "agent has no upgrade endpoint".into()
            }
        );
        assert!(!up.can_push());
        // A refusal recorded while its selection is current surfaces at once.
        let mut up = bound_a();
        assert!(up.begin("0.5.1", "v0.5.2", Some("nonce-a")));
        up.record_refusal(
            Selection {
                source: source_a(),
                generation: 1,
            },
            "read-only token scope".into(),
        );
        assert_eq!(
            up.phase(),
            &Phase::Unsupported {
                reason: "read-only token scope".into()
            }
        );
    }

    /// C2 residual: refusals are keyed by (SourceId, generation). A refusal
    /// recorded for an earlier generation of a host must not suppress a fresh
    /// attempt after the operator re-selects that same host.
    #[test]
    fn a_refusal_from_an_earlier_generation_does_not_suppress_the_same_source() {
        let mut up = bound_a();
        assert!(up.begin("0.5.1", "v0.5.2", Some("nonce-a")));
        up.replied(classify(404, ""), 1_000);
        assert_eq!(
            up.phase(),
            &Phase::Unsupported {
                reason: "agent has no upgrade endpoint".into()
            }
        );
        assert!(!up.can_push());
        // The operator re-selects the same host under a new generation: a new
        // epoch, so the earlier 404 is not this attempt's answer.
        up.select(source_a(), 2);
        assert_eq!(up.phase(), &Phase::Idle, "the earlier refusal survived");
        assert!(
            up.can_push(),
            "the earlier generation's 404 suppressed a fresh attempt"
        );
        assert!(up.begin("0.5.1", "v0.5.2", Some("nonce-b")));
        // The earlier generation's refusal is still remembered for exactly the
        // epoch that earned it.
        assert_eq!(
            up.refusal_for(&Selection {
                source: source_a(),
                generation: 1
            }),
            Some("agent has no upgrade endpoint")
        );
        assert_eq!(
            up.refusal_for(&Selection {
                source: source_a(),
                generation: 2
            }),
            None
        );
    }

    #[test]
    fn plan_refuses_before_the_endpoint_release_and_without_an_arch() {
        // The endpoint arrived in 0.5.1: an older agent is never asked.
        for agent in ["0.4.4", "0.5.0", "v0.4.4", "0.5.0-beta.1"] {
            assert!(
                matches!(
                    plan(Some(agent), "v0.5.1", Some("x86_64")),
                    Plan::Notice { .. }
                ),
                "{agent} must not be sent a push"
            );
        }
        // The first release with the route, on a Linux x86_64 host.
        assert_eq!(
            plan(Some("0.5.1"), "v0.5.1", Some("x86_64")),
            Plan::Notice {
                reason: "agent 0.5.1 is already at v0.5.1".into()
            }
        );
        assert_eq!(
            plan(Some("0.5.1"), "v0.5.2", Some("x86_64")),
            Plan::Push {
                asset: AGENT_LINUX_X86_64_ASSET
            }
        );
        // No architecture, an unreadable one, or a host with no published
        // package: the notice, never a guess.
        for arch in [None, Some(""), Some("aarch64"), Some("arm64"), Some("x86")] {
            assert!(
                matches!(plan(Some("0.5.1"), "v0.5.2", arch), Plan::Notice { .. }),
                "{arch:?} must not select a package"
            );
        }
        // Missing and unreadable agent versions, and an unreadable target.
        assert!(matches!(
            plan(None, "v0.5.2", Some("x86_64")),
            Plan::Notice { .. }
        ));
        assert!(matches!(
            plan(Some("dev"), "v0.5.2", Some("x86_64")),
            Plan::Notice { .. }
        ));
        assert!(matches!(
            plan(Some("0.4.4"), "not-a-version", Some("x86_64")),
            Plan::Notice { .. }
        ));
    }

    /// C4: a tag outside the stable domain is refused here, before a download,
    /// and falls back to the notice rather than being attempted and answered
    /// `400` by the agent. The accepted side is the agent's own table.
    #[test]
    fn a_prerelease_or_outside_domain_target_is_refused_before_dispatch() {
        for target in [
            "v0.6.0-rc.1",
            "0.6.0-beta",
            "0.6.0.0.0",
            "0.6.0+meta",
            "1",
            "dev",
            "V0.6.0",
        ] {
            match plan(Some("0.5.1"), target, Some("x86_64")) {
                Plan::Notice { reason } => {
                    assert!(
                        reason.contains("stable"),
                        "{target:?}: refusal does not name the domain: {reason}"
                    );
                }
                Plan::Push { .. } => panic!("{target:?} was dispatched"),
            }
        }
        // The stable forms, including four components and a two-component
        // target, are pushed (missing components count as zero).
        for target in ["v0.5.2", "0.5.2.0", "0.6", "0.5.1.1"] {
            assert!(
                matches!(
                    plan(Some("0.5.1"), target, Some("x86_64")),
                    Plan::Push { .. }
                ),
                "{target:?} must be dispatched"
            );
        }
        // A running pre-release is not read as a stable version to upgrade
        // from: it is unknown, so the notice is shown.
        assert!(matches!(
            plan(Some("0.5.1-rc.1"), "v0.5.2", Some("x86_64")),
            Plan::Notice { .. }
        ));
    }

    #[test]
    fn reply_classification_covers_the_named_refusals() {
        assert_eq!(classify(202, ""), Reply::Accepted);
        // Named refusals keep the agent's own reason text.
        assert_eq!(
            classify(403, "remote upgrade disabled"),
            Reply::Unsupported {
                reason: "remote upgrade disabled".into()
            }
        );
        assert_eq!(
            classify(403, "read-only token scope"),
            Reply::Unsupported {
                reason: "read-only token scope".into()
            }
        );
        assert_eq!(
            classify(501, "unsupported platform"),
            Reply::Unsupported {
                reason: "unsupported platform".into()
            }
        );
        // The corrected reply contract: the user manager refusing the unit is
        // also 501, and lands unsupported exactly like the platform case.
        assert_eq!(
            classify(501, "unsupported manager"),
            Reply::Unsupported {
                reason: "unsupported manager".into()
            }
        );
        assert_eq!(
            classify(501, ""),
            Reply::Unsupported {
                reason: "unsupported platform or manager".into()
            }
        );
        // A refusal body is not required for the three status-only cases.
        assert_eq!(
            classify(404, ""),
            Reply::Unsupported {
                reason: "agent has no upgrade endpoint".into()
            }
        );
        assert_eq!(
            classify(403, "  "),
            Reply::Unsupported {
                reason: "remote upgrade disabled".into()
            }
        );
        // Everything else is a failure with a named reason.
        for status in [400u16, 409, 413, 422, 500, 502] {
            assert_eq!(
                classify(status, "target version is not newer"),
                Reply::Failed {
                    reason: format!("{status}: target version is not newer")
                }
            );
            assert!(matches!(classify(status, ""), Reply::Failed { .. }));
        }
    }

    #[test]
    fn the_route_is_derived_from_the_stored_source_address() {
        assert_eq!(
            upgrade_url("ws://192.0.2.10:45976/ws").as_deref(),
            Some("http://192.0.2.10:45976/agent-upgrade")
        );
        // A bare host takes the same default port and path normalization the
        // session does, and a token in the stored query never reaches the URL.
        assert_eq!(
            upgrade_url("host-a").as_deref(),
            Some("http://host-a:45976/agent-upgrade")
        );
        assert_eq!(
            upgrade_url("ws://host-a:45976/ws?token=SECRET").as_deref(),
            Some("http://host-a:45976/agent-upgrade")
        );
        assert_eq!(
            upgrade_url("wss://host-a/ws").as_deref(),
            Some("https://host-a:45976/agent-upgrade")
        );
        assert_eq!(upgrade_url("http://not-ws/ws"), None);
        assert_eq!(upgrade_url(""), None);
    }

    #[test]
    fn release_urls_are_pinned_to_the_target_tag() {
        assert_eq!(
            release_asset_url("v0.5.1", AGENT_LINUX_X86_64_ASSET).as_deref(),
            Some(
                "https://github.com/Ebbwater/ebbtop/releases/download/v0.5.1/ebbtop-agent-linux-x86_64.tar.gz"
            )
        );
        // The tag is normalized, so a tag without the prefix and one carrying
        // build metadata address the same published file.
        assert_eq!(
            release_asset_url("0.5.1", AGENT_LINUX_X86_64_ASSET),
            release_asset_url("v0.5.1", AGENT_LINUX_X86_64_ASSET)
        );
        assert_eq!(
            release_sums_url("v0.5.1").as_deref(),
            Some("https://github.com/Ebbwater/ebbtop/releases/download/v0.5.1/SHA256SUMS")
        );
        // Junk cannot become a URL at all.
        assert_eq!(release_asset_url("../../etc", "x"), None);
        assert_eq!(release_sums_url(""), None);
        // C4: only the stable domain addresses a release.
        for outside in ["v0.5.1-rc.1", "0.5.1.0.1", "1", "dev", "0.5.1+meta"] {
            assert_eq!(
                release_asset_url(outside, AGENT_LINUX_X86_64_ASSET),
                None,
                "{outside:?} produced an asset URL"
            );
            assert_eq!(release_sums_url(outside), None, "{outside:?}");
        }
    }

    /// Read one HTTP request (headers plus Content-Length body) off `sock`.
    fn read_request(sock: &mut std::net::TcpStream) -> Vec<u8> {
        use std::io::Read;
        let mut req = Vec::new();
        let mut buf = [0u8; 4096];
        loop {
            let n = sock.read(&mut buf).expect("read");
            if n == 0 {
                break;
            }
            req.extend_from_slice(&buf[..n]);
            if let Some(pos) = req.windows(4).position(|w| w == b"\r\n\r\n") {
                let head = String::from_utf8_lossy(&req[..pos]).to_lowercase();
                let want = head
                    .lines()
                    .find_map(|l| l.trim().strip_prefix("content-length:"))
                    .and_then(|v| v.trim().parse::<usize>().ok())
                    .unwrap_or(0);
                if req.len() >= pos + 4 + want {
                    break;
                }
            }
        }
        req
    }

    /// Serve exactly one HTTP request on loopback and answer with `response`.
    /// Returns the route URL for the agent port and the captured request bytes.
    fn serve_once(response: &'static str) -> (String, std::thread::JoinHandle<Vec<u8>>) {
        use std::io::Write;
        use std::net::TcpListener;
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        let addr = listener.local_addr().expect("local addr");
        let handle = std::thread::spawn(move || {
            let (mut sock, _) = listener.accept().expect("accept");
            let req = read_request(&mut sock);
            sock.write_all(response.as_bytes()).expect("write");
            let _ = sock.flush();
            req
        });
        (format!("http://{addr}{ENDPOINT}"), handle)
    }

    /// One HTTP response with a fixed body and `connection: close`.
    fn response(status: &str, body: &[u8]) -> Vec<u8> {
        let mut out = format!(
            "HTTP/1.1 {status}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
            body.len()
        )
        .into_bytes();
        out.extend_from_slice(body);
        out
    }

    /// Serve exactly one request and answer with these exact response bytes,
    /// then half-close. No `Content-Length` is synthesised: a test can end the
    /// body before its framing does, exactly like the agent's deferred start
    /// failing after the JSON chunk.
    fn serve_raw(response: &'static [u8]) -> (String, std::thread::JoinHandle<Vec<u8>>) {
        use std::io::Write;
        use std::net::TcpListener;
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        let addr = listener.local_addr().expect("local addr");
        let handle = std::thread::spawn(move || {
            let (mut sock, _) = listener.accept().expect("accept");
            let req = read_request(&mut sock);
            sock.write_all(response).expect("write");
            let _ = sock.flush();
            let _ = sock.shutdown(std::net::Shutdown::Write);
            req
        });
        (format!("http://{addr}{ENDPOINT}"), handle)
    }

    /// Serve `responses` in order, one connection each, and capture every
    /// request. Returns the base URL and the join handle.
    fn serve_times(responses: Vec<Vec<u8>>) -> (String, std::thread::JoinHandle<Vec<Vec<u8>>>) {
        use std::io::Write;
        use std::net::TcpListener;
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        let addr = listener.local_addr().expect("local addr");
        let handle = std::thread::spawn(move || {
            let mut reqs = Vec::new();
            for body in responses {
                let (mut sock, _) = listener.accept().expect("accept");
                reqs.push(read_request(&mut sock));
                sock.write_all(&body).expect("write");
                let _ = sock.flush();
            }
            reqs
        });
        (format!("http://{addr}"), handle)
    }

    fn sha256_hex(bytes: &[u8]) -> String {
        use sha2::Digest;
        sha2::Sha256::digest(bytes)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect()
    }

    /// The request the agent actually receives: the credential in the `Bearer`
    /// header, both 0.5.1 headers, and the package bytes as the body. All three
    /// are the contract the agent's own tests check from the other side.
    #[test]
    fn the_post_carries_the_credential_both_headers_and_the_bytes() {
        let (url, handle) =
            serve_once("HTTP/1.1 202 Accepted\r\ncontent-length: 2\r\nconnection: close\r\n\r\n{}");
        let reply = post_package(&url, "tok-SENTINEL", "v0.5.2", "aa11bb22", b"PACKAGE-BYTES")
            .expect("the loopback agent answered");
        assert_eq!(reply, Reply::Accepted);
        let req = handle.join().expect("server thread");
        let text = String::from_utf8_lossy(&req).to_string();
        let lower = text.to_lowercase();
        assert!(
            lower.starts_with("post /agent-upgrade "),
            "wrong route: {text}"
        );
        assert!(
            lower.contains("authorization: bearer tok-sentinel"),
            "credential missing or mangled: {text}"
        );
        assert!(
            lower.contains("x-ebbtop-target-version: 0.5.2"),
            "target header missing: {text}"
        );
        assert!(
            lower.contains("x-ebbtop-sha256: aa11bb22"),
            "sha256 header missing: {text}"
        );
        assert!(text.contains("PACKAGE-BYTES"), "body missing: {text}");
    }

    /// A refusal on the wire maps straight to the client state: `403` flag off
    /// and `404` old agent both end in `Unsupported`, which is never retried.
    #[test]
    fn a_refusal_on_the_wire_lands_in_unsupported() {
        let (url, handle) = serve_once(
            "HTTP/1.1 403 Forbidden\r\ncontent-length: 23\r\nconnection: close\r\n\r\nremote upgrade disabled",
        );
        let reply = post_package(&url, "tok", "v0.5.2", "aa", b"x").expect("answered");
        assert_eq!(
            reply,
            Reply::Unsupported {
                reason: "remote upgrade disabled".into()
            }
        );
        let _ = handle.join();

        let (url, handle) =
            serve_once("HTTP/1.1 404 Not Found\r\ncontent-length: 0\r\nconnection: close\r\n\r\n");
        let reply = post_package(&url, "tok", "v0.5.2", "aa", b"x").expect("answered");
        assert_eq!(
            reply,
            Reply::Unsupported {
                reason: "agent has no upgrade endpoint".into()
            }
        );
        let _ = handle.join();
    }

    /// Section 5.1: a `202` whose body ends with an error is the retryable
    /// `failed` disposition, never `confirmed`. The agent sends the status,
    /// then the JSON chunk, then the deferred start: a start failure ends the
    /// body with an error.
    #[test]
    fn a_202_whose_body_ends_with_an_error_is_failed_and_never_confirmed() {
        // 202, the JSON chunk, then a chunk header that never completes: the
        // body ends with an error instead of the clean terminator.
        const ENDS_WITH_ERROR: &[u8] = b"HTTP/1.1 202 Accepted\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n2\r\n{}\r\n5\r\n";
        let (url, handle) = serve_raw(ENDS_WITH_ERROR);
        let reply = post_package(&url, "tok", "v0.5.2", "aa", b"x").expect("answered");
        let _ = handle.join();
        assert!(
            matches!(reply, Reply::Failed { .. }),
            "an errored 202 body was not failed: {reply:?}"
        );
        // It lands in `failed`, stays retryable, and a later target-version
        // frame never turns it into a confirmation.
        let mut up = bound_a();
        assert!(up.begin("0.5.1", "v0.5.2", Some("nonce-a")));
        up.replied(reply, 1_000);
        assert!(
            matches!(up.phase(), Phase::Failed { reason } if reason.contains("202")),
            "unexpected phase: {:?}",
            up.phase()
        );
        assert!(up.can_push(), "a failed 202 body must stay retryable");
        assert!(
            !up.observe(Some("0.5.2"), Some("nonce-b"), 2_000),
            "a failed 202 body was confirmed"
        );
        assert!(matches!(up.phase(), Phase::Failed { .. }));
    }

    /// Section 5.1: the same for a body that stops right after the JSON chunk.
    /// The clean chunked end (the control) is the only `Accepted`.
    #[test]
    fn a_202_body_truncated_after_the_json_chunk_is_failed_not_accepted() {
        const TRUNCATED: &[u8] = b"HTTP/1.1 202 Accepted\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n2\r\n{}\r\n";
        let (url, handle) = serve_raw(TRUNCATED);
        let reply = post_package(&url, "tok", "v0.5.2", "aa", b"x").expect("answered");
        let _ = handle.join();
        assert!(
            matches!(reply, Reply::Failed { .. }),
            "a truncated 202 body was not failed: {reply:?}"
        );
        let mut up = bound_a();
        assert!(up.begin("0.5.1", "v0.5.2", Some("nonce-a")));
        up.replied(reply, 1_000);
        assert!(matches!(up.phase(), Phase::Failed { .. }));
        assert!(up.can_push(), "a truncated 202 body must stay retryable");
        assert!(
            !up.observe(Some("0.5.2"), Some("nonce-b"), 2_000),
            "a truncated 202 body was confirmed"
        );
        assert!(matches!(up.phase(), Phase::Failed { .. }));

        // Control: the same 202 with the terminating chunk is `Accepted`.
        const CLEAN: &[u8] = b"HTTP/1.1 202 Accepted\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n2\r\n{}\r\n0\r\n\r\n";
        let (url, handle) = serve_raw(CLEAN);
        let reply = post_package(&url, "tok", "v0.5.2", "aa", b"x").expect("answered");
        let _ = handle.join();
        assert_eq!(
            reply,
            Reply::Accepted,
            "a clean chunked 202 body was refused"
        );
    }

    /// A transport failure is a `Failed` with no credential in its text: the
    /// error a pane shows and a log line records must never carry the token.
    #[test]
    fn a_transport_failure_never_carries_the_credential() {
        let err = post_package(
            "http://127.0.0.1:1/agent-upgrade",
            "tok-SENTINEL",
            "v0.5.2",
            "aa11",
            b"x",
        )
        .expect_err("a closed port must fail");
        assert!(!err.contains("tok-SENTINEL"), "leaked credential: {err}");
        assert!(
            err.to_lowercase().contains("agent upgrade request failed"),
            "unexpected error text: {err}"
        );
    }

    /// C1: the POST body is the exact buffer the trusted `SHA256SUMS` verified.
    /// A stand-in for the old shared destination path (a directory, so nothing
    /// can be renamed onto it) is never consulted: the push no longer reopens a
    /// pathname after the check, so the request succeeds and carries the
    /// verified bytes while the old handoff would have failed to read or
    /// replace that path.
    #[test]
    fn the_posted_bytes_are_the_bytes_that_were_verified() {
        const PACKAGE: &[u8] = b"AGENT-PACKAGE-FIXTURE-BYTES";
        let digest = sha256_hex(PACKAGE);
        let sums = format!("{digest}  {AGENT_LINUX_X86_64_ASSET}\n");
        let (release, release_handle) = serve_times(vec![
            response("200 OK", sums.as_bytes()),
            response("200 OK", PACKAGE),
        ]);
        let (agent, agent_handle) = serve_times(vec![response("202 Accepted", b"{}")]);
        // The path the pre-correction code downloaded to and then reopened for
        // the request. A directory is a portable "not a file this process can
        // replace or read": the new handoff never touches it.
        let decoy = crate::update::download_dest_path("v0.5.2", AGENT_LINUX_X86_64_ASSET);
        let _ = std::fs::remove_dir_all(&decoy);
        let _ = std::fs::remove_file(&decoy);
        std::fs::create_dir_all(&decoy).expect("occupy the old shared destination path");
        let reply = run_with_urls(
            &format!("{agent}{ENDPOINT}"),
            "tok",
            "v0.5.2",
            AGENT_LINUX_X86_64_ASSET,
            &format!("{release}/asset"),
            &format!("{release}/SHA256SUMS"),
        )
        .expect("the fake release and agent answered");
        assert_eq!(reply, Reply::Accepted);
        let reqs = agent_handle.join().expect("agent thread");
        let req = &reqs[0];
        let text = String::from_utf8_lossy(req);
        assert!(
            text.to_lowercase()
                .contains(&format!("x-ebbtop-sha256: {digest}")),
            "the digest header is not the verified digest: {text}"
        );
        assert!(
            req.windows(PACKAGE.len()).any(|w| w == PACKAGE),
            "the POST body is not the verified bytes"
        );
        let _ = std::fs::remove_dir_all(&decoy);
        let _ = release_handle.join();
    }

    /// C1 negative control: bytes that fail the trusted digest never reach the
    /// agent at all, so no unverified body can be posted.
    #[test]
    fn a_hash_mismatch_never_reaches_the_agent() {
        const PACKAGE: &[u8] = b"TAMPERED-PACKAGE";
        let wrong = "0".repeat(64);
        let sums = format!("{wrong}  {AGENT_LINUX_X86_64_ASSET}\n");
        let (release, release_handle) = serve_times(vec![
            response("200 OK", sums.as_bytes()),
            response("200 OK", PACKAGE),
        ]);
        let agent = std::net::TcpListener::bind("127.0.0.1:0").expect("bind agent");
        agent.set_nonblocking(true).expect("nonblocking");
        let addr = agent.local_addr().expect("addr");
        let err = run_with_urls(
            &format!("http://{addr}{ENDPOINT}"),
            "tok",
            "v0.5.2",
            AGENT_LINUX_X86_64_ASSET,
            &format!("{release}/asset"),
            &format!("{release}/SHA256SUMS"),
        )
        .expect_err("the digests disagree");
        assert!(err.contains("hash mismatch"), "unexpected error: {err}");
        assert!(
            agent.accept().is_err(),
            "the agent received a request for unverified bytes"
        );
        let _ = release_handle.join();
    }

    #[test]
    fn the_header_carries_the_version_without_the_tag_prefix() {
        assert_eq!(header_version("v0.5.1").as_deref(), Some("0.5.1"));
        assert_eq!(header_version("0.5.1").as_deref(), Some("0.5.1"));
        assert_eq!(header_version("0.5").as_deref(), Some("0.5"));
        assert_eq!(header_version("v0.5.1.0").as_deref(), Some("0.5.1.0"));
        // C4: outside the stable domain there is no header at all.
        assert_eq!(header_version("v0.5.1+build.7"), None);
        assert_eq!(header_version("0.5.1-rc.1"), None);
        assert_eq!(header_version("0.5.1.0.1"), None);
        assert_eq!(header_version("junk"), None);
        // The published package name the endpoint is fed is the release's own.
        assert_eq!(AGENT_LINUX_X86_64_ASSET, "ebbtop-agent-linux-x86_64.tar.gz");
    }
}
