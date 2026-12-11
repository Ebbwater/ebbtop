//! Pushed agent upgrade: the client half (spec: agent/client lockstep design,
//! sections 5.4, 5.5 and 7).
//!
//! The operator clicks once in Settings > Connection. This module then decides
//! whether a push is allowed at all, downloads the host's package through the
//! updater's verified path, posts it to `POST /agent-upgrade` on the agent's
//! existing port, and maps the agent's answer onto the five client states:
//! `confirmed`, `rolled_back`, `unsupported`, `failed`, plus idle/in-flight.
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
/// restart, the installer's probes and a rollback.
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
    if version::agent_version_label(Some(agent)).is_none() {
        return Plan::Notice {
            reason: format!("unreadable agent version {agent:?}"),
        };
    }
    if version::agent_version_label(Some(target)).is_none() {
        return Plan::Notice {
            reason: format!("unreadable release target {target:?}"),
        };
    }
    if !version::agent_behind(agent, target) {
        return Plan::Notice {
            reason: format!("agent {agent} is already at {target}"),
        };
    }
    // The endpoint arrived in 0.5.1; an older agent has no route to answer.
    if version::agent_behind(agent, ENDPOINT_MIN_VERSION) {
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

/// The agent's answer, reduced to what the client acts on (section 5.5).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reply {
    /// `202`: the package was accepted and one unit will run it.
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
        403 | 404 | 501 => Reply::Unsupported {
            reason: named(match status {
                403 => "remote upgrade disabled",
                404 => "agent has no upgrade endpoint",
                _ => "unsupported platform",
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
    InFlight { from: String, target: String },
    /// `202`: the agent is restarting. The client is watching it.
    Upgrading {
        from: String,
        target: String,
        /// The host's per-boot nonce before the push.
        boot_nonce: Option<String>,
        started_ms: u64,
    },
    /// `confirmed`: the host reports the target version.
    Confirmed { from: String, to: String },
    /// `rolled_back`: the host restarted and kept the old version.
    RolledBack { from: String, target: String },
    /// `unsupported`: the host or the credential refused the route.
    Unsupported { reason: String },
    /// `failed`: transport, hash, a named `4xx`/`5xx`, or no confirmation.
    Failed { reason: String },
}

/// The push state machine, plus the one fact that outlives a single attempt:
/// that this host answered `unsupported`.
#[derive(Debug, Default)]
pub struct AgentUpgrade {
    phase: Phase,
    /// Sticky for the session. Set by the first `Unsupported` reply; nothing
    /// clears it, so a `404` cannot turn into a retry loop on a host that will
    /// answer `404` for ever.
    unsupported: Option<String>,
}

impl AgentUpgrade {
    pub fn phase(&self) -> &Phase {
        &self.phase
    }

    /// True while nothing is in flight and this host has never refused.
    pub fn can_push(&self) -> bool {
        self.unsupported.is_none()
            && matches!(
                self.phase,
                Phase::Idle
                    | Phase::Confirmed { .. }
                    | Phase::RolledBack { .. }
                    | Phase::Failed { .. }
            )
    }

    /// The sticky refusal, if this host answered `unsupported`.
    #[cfg(test)]
    pub fn unsupported_reason(&self) -> Option<&str> {
        self.unsupported.as_deref()
    }

    /// Mark the attempt in flight. Returns false when a request must not be
    /// made: one is already running, or the host refused earlier this session.
    pub fn begin(&mut self, from: &str, target: &str) -> bool {
        if !self.can_push() {
            return false;
        }
        self.phase = Phase::InFlight {
            from: from.trim().to_string(),
            target: target.trim().to_string(),
        };
        true
    }

    /// The agent answered. `boot_nonce` and `now_ms` are recorded for the watch
    /// only when the answer was `202`.
    pub fn replied(&mut self, reply: Reply, boot_nonce: Option<&str>, now_ms: u64) {
        match reply {
            Reply::Accepted => {
                if let Phase::InFlight { from, target } = &self.phase {
                    self.phase = Phase::Upgrading {
                        from: from.clone(),
                        target: target.clone(),
                        boot_nonce: boot_nonce.map(str::to_string),
                        started_ms: now_ms,
                    };
                }
            }
            Reply::Unsupported { reason } => {
                self.unsupported = Some(reason.clone());
                self.phase = Phase::Unsupported { reason };
            }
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
    /// `confirmed`: the host reports the target version. `rolled_back`: the
    /// per-boot nonce changed while the version did not — a restart that kept
    /// the old binary, which is the installer's rollback and not a slow
    /// upgrade. The watch window ends in `failed` rather than waiting for ever.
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
            // A restart that kept the old version: the nonce is the signal, not
            // the clock. Both sides must be readable before "changed" means
            // anything; an agent that reports no nonce keeps waiting.
            let restarted = match (boot_nonce.map(str::trim), before.as_deref()) {
                (Some(now), Some(then)) => now != then,
                _ => false,
            };
            if restarted {
                self.phase = Phase::RolledBack { from, target };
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
/// target is not a version this build can read.
fn tag_for_url(target: &str) -> Option<String> {
    version::agent_version_label(Some(target))
}

/// Version header value: the target without the `v` the tag carries
/// (`X-Ebbtop-Target-Version: 0.5.1`).
pub fn header_version(target: &str) -> Option<String> {
    Some(
        version::agent_version_label(Some(target))?
            .trim_start_matches('v')
            .to_string(),
    )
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
    let body = resp.text().unwrap_or_default();
    Ok(classify(status, &body))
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
    // The same temp location and the same verified path the client updater uses:
    // one hasher, one download implementation, one SHA256SUMS check.
    let dest = crate::update::download_dest_path(target, asset);
    let (progress, _rx) = mpsc::channel();
    let sha256 = crate::update::download_verified_hash(&url, &sums, asset, &dest, &progress)?;
    let package = std::fs::read(&dest).map_err(|e| format!("read {asset}: {e}"))?;
    let result = post_package(&endpoint, token, target, &sha256, &package);
    let _ = std::fs::remove_file(&dest);
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use ebbtop_core::update::AGENT_LINUX_X86_64_ASSET;

    #[test]
    fn idle_is_the_starting_state_and_a_push_is_allowed() {
        let mut up = AgentUpgrade::default();
        assert_eq!(up.phase(), &Phase::Idle);
        assert!(up.can_push());
        assert_eq!(up.unsupported_reason(), None);
        assert!(up.begin("0.4.4", "v0.5.1"));
        // One request at a time.
        assert!(!up.begin("0.4.4", "v0.5.1"));
        assert_eq!(
            up.phase(),
            &Phase::InFlight {
                from: "0.4.4".into(),
                target: "v0.5.1".into()
            }
        );
    }

    #[test]
    fn a_202_moves_to_upgrading_and_the_target_version_confirms_it() {
        let mut up = AgentUpgrade::default();
        assert!(up.begin("0.4.4", "v0.5.1"));
        up.replied(classify(202, ""), Some("nonce-a"), 1_000);
        assert_eq!(
            up.phase(),
            &Phase::Upgrading {
                from: "0.4.4".into(),
                target: "v0.5.1".into(),
                boot_nonce: Some("nonce-a".into()),
                started_ms: 1_000,
            }
        );
        // Still the old agent, same boot: a slow upgrade, not a rollback.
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

    #[test]
    fn a_changed_boot_nonce_with_the_old_version_is_a_rollback() {
        let mut up = AgentUpgrade::default();
        assert!(up.begin("0.4.4", "v0.5.1"));
        up.replied(classify(202, ""), Some("nonce-a"), 1_000);
        // The restarted host reports the old build under a new nonce: the
        // installer rolled back, so the journal is the next step.
        assert!(up.observe(Some("0.4.4"), Some("nonce-b"), 5_000));
        assert_eq!(
            up.phase(),
            &Phase::RolledBack {
                from: "0.4.4".into(),
                target: "v0.5.1".into()
            }
        );
    }

    #[test]
    fn a_silent_host_fails_when_the_watch_window_ends() {
        let mut up = AgentUpgrade::default();
        assert!(up.begin("0.4.4", "v0.5.1"));
        up.replied(classify(202, ""), Some("nonce-a"), 1_000);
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
        ] {
            let mut up = AgentUpgrade::default();
            assert!(up.begin("0.4.4", "v0.5.1"));
            up.replied(classify(status, body), None, 1_000);
            assert!(
                matches!(up.phase(), Phase::Unsupported { .. }),
                "{status} {body:?} must be unsupported"
            );
            assert!(up.unsupported_reason().is_some(), "{status} {body:?}");
            assert!(!up.can_push(), "{status} {body:?} must not be retried");
            assert!(
                !up.begin("0.4.4", "v0.5.1"),
                "{status} {body:?} started a second request"
            );
        }
    }

    #[test]
    fn a_failed_reply_names_the_reason_and_may_be_retried() {
        let mut up = AgentUpgrade::default();
        assert!(up.begin("0.4.4", "v0.5.1"));
        up.replied(classify(500, "staging failed"), None, 1_000);
        assert_eq!(
            up.phase(),
            &Phase::Failed {
                reason: "500: staging failed".into()
            }
        );
        assert!(up.can_push(), "a transient failure may be retried");
        // A local failure (transport, hash) lands the same way.
        let mut up = AgentUpgrade::default();
        assert!(up.begin("0.4.4", "v0.5.1"));
        up.fail("hash mismatch for ebbtop-agent-linux-x86_64.tar.gz");
        assert!(matches!(up.phase(), Phase::Failed { .. }));
    }

    /// The card's no-retry rule, stated as its own case: the first `404` (an
    /// agent from before 0.5.1) ends the push for the session.
    #[test]
    fn a_404_is_never_retried_in_the_session() {
        let mut up = AgentUpgrade::default();
        assert!(up.begin("0.5.0", "v0.5.1"));
        up.replied(classify(404, ""), None, 1_000);
        assert_eq!(
            up.phase(),
            &Phase::Unsupported {
                reason: "agent has no upgrade endpoint".into()
            }
        );
        assert!(!up.can_push());
        assert!(!up.begin("0.5.0", "v0.5.1"));
        assert_eq!(
            up.unsupported_reason(),
            Some("agent has no upgrade endpoint")
        );
        // A newer target does not clear it either: the host has no route.
        assert!(!up.begin("0.5.0", "v0.6.0"));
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
    }

    /// Serve exactly one HTTP request on loopback and answer with `response`.
    /// Returns the route URL for the agent port and the captured request bytes.
    fn serve_once(response: &'static str) -> (String, std::thread::JoinHandle<Vec<u8>>) {
        use std::io::{Read, Write};
        use std::net::TcpListener;
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        let addr = listener.local_addr().expect("local addr");
        let handle = std::thread::spawn(move || {
            let (mut sock, _) = listener.accept().expect("accept");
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
            sock.write_all(response.as_bytes()).expect("write");
            let _ = sock.flush();
            req
        });
        (format!("http://{addr}{ENDPOINT}"), handle)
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

    #[test]
    fn the_header_carries_the_version_without_the_tag_prefix() {
        assert_eq!(header_version("v0.5.1").as_deref(), Some("0.5.1"));
        assert_eq!(header_version("0.5.1").as_deref(), Some("0.5.1"));
        assert_eq!(header_version("v0.5.1+build.7").as_deref(), Some("0.5.1"));
        assert_eq!(header_version("junk"), None);
        // The published package name the endpoint is fed is the release's own.
        assert_eq!(AGENT_LINUX_X86_64_ASSET, "ebbtop-agent-linux-x86_64.tar.gz");
    }
}
