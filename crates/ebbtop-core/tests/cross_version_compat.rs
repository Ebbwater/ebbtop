//! Cross-version compatibility gate for the ws token carrier.
//!
//! The 0.5.3 incident: the client moved the token from `?token=` to
//! the `Authorization: Bearer` handshake header, and met pre-0.5.3
//! agents that only understood the query form. Those agents complete
//! the upgrade and close at once — the same disposition the real
//! agent uses for a wrong token (`crates/ebbtop-agent/src/ws.rs`) —
//! so a correct token against a merely old agent presented as a wrong
//! token. The policy in `docs/release-compatibility.md` requires dual
//! support on both ends for at least one full release overlap; these
//! tests are the client half of that gate, against a simulated
//! pre-header agent.
//!
//! The fixture is a minimal `tokio-tungstenite` server on
//! `127.0.0.1:0`. Its handshake callback records both carriers, then:
//!
//! - `PreHeader` (the 0.5.2 agent): serves only a correct `?token=`
//!   query token. A header-only handshake — correct token or not — is
//!   invisible to it and is closed without a reply, exactly as
//!   observed in the incident.
//! - `HeaderOnly` (a header-capable agent): serves only a correct
//!   `Authorization: Bearer` header and closes a query-only handshake.
//!
//! A refused connection first consumes the probe's single
//! `get_metrics` frame (bounded by a deadline), then closes. The real
//! agent closes unread; consuming the frame first presents the same
//! observable close-before-reply to the client while avoiding a
//! reset race against the client's send on loopback.
//!
//! Only the public client API is exercised: `probe_once` and the
//! `TokenCarrier` it reports. Tokens below are obvious fakes.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ebbtop_core::client::{TokenCarrier, probe_once};
use futures_util::{SinkExt, StreamExt};
use tokio_tungstenite::tungstenite::Message;

const CORRECT_TOKEN: &str = "fake-correct-token-for-compat-test-0001";
const WRONG_TOKEN: &str = "fake-wrong-token-for-compat-test-9999";
const HOSTNAME: &str = "compat-fakehost";

/// Minimal metrics frame that decodes via `wire::decode_metrics`
/// (adapted from the `probe_returns_hostname` fixture in `client.rs`).
const METRICS_JSON: &str = r#"{"sampled_at_ms":1700000000000,"cpu_total":1.0,"cpu_per_core":[1.0],"mem_total":8,"mem_used":4,"swap_total":0,"swap_used":0,"hostname":"compat-fakehost"}"#;

const DEADLINE: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FakeAgentMode {
    /// Pre-0.5.3 agent: query carrier only, header ignored.
    PreHeader,
    /// Header-capable agent: header carrier only, query ignored.
    HeaderOnly,
}

/// What the handshake callback saw, per connection.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Handshake {
    header_token: Option<String>,
    query_token: Option<String>,
}

/// The `Bearer` token from the `Authorization` header, if present.
fn header_token(headers: &tokio_tungstenite::tungstenite::http::HeaderMap) -> Option<String> {
    headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .map(str::to_string)
}

/// The raw `token` query value, if present. The fake tokens carry no
/// characters that need percent-decoding.
fn query_token(uri: &tokio_tungstenite::tungstenite::http::Uri) -> Option<String> {
    let query = uri.query()?;
    for pair in query.split('&') {
        if let Some(v) = pair.strip_prefix("token=") {
            return Some(v.to_string());
        }
    }
    None
}

/// Spawn a fake agent on an ephemeral loopback port. Returns the
/// `ws://` base the probe connects to and the connection count, so a
/// test can prove whether a fallback attempt happened at all.
// The handshake callback's `Err` variant is tungstenite's mandated
// `ErrorResponse` type; the callback never constructs it (always `Ok`).
#[allow(clippy::result_large_err)]
async fn spawn_fake_agent(mode: FakeAgentMode) -> (String, Arc<AtomicUsize>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind fake agent on loopback");
    let addr = listener.local_addr().expect("fake agent addr");
    let connections = Arc::new(AtomicUsize::new(0));
    let seen_count = Arc::clone(&connections);

    tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                return;
            };
            seen_count.fetch_add(1, Ordering::Relaxed);

            let handshake: Arc<Mutex<Option<Handshake>>> = Arc::new(Mutex::new(None));
            let slot = Arc::clone(&handshake);
            let accepted = tokio_tungstenite::accept_hdr_async(
                stream,
                move |req: &tokio_tungstenite::tungstenite::http::Request<()>,
                      resp: tokio_tungstenite::tungstenite::http::Response<()>| {
                    *slot.lock().expect("handshake slot poisoned") = Some(Handshake {
                        header_token: header_token(req.headers()),
                        query_token: query_token(req.uri()),
                    });
                    Ok(resp)
                },
            )
            .await;
            let Ok(mut ws) = accepted else {
                continue;
            };

            let authorized = {
                let guard = handshake.lock().expect("handshake slot poisoned");
                match mode {
                    FakeAgentMode::PreHeader => guard
                        .as_ref()
                        .is_some_and(|h| h.query_token.as_deref() == Some(CORRECT_TOKEN)),
                    FakeAgentMode::HeaderOnly => guard
                        .as_ref()
                        .is_some_and(|h| h.header_token.as_deref() == Some(CORRECT_TOKEN)),
                }
            };

            if !authorized {
                // Close before replying, as a token refusal (or, for
                // the pre-header agent, an unrecognised carrier) does.
                let _ = tokio::time::timeout(Duration::from_secs(2), ws.next()).await;
                let _ = ws.close(None).await;
                continue;
            }

            while let Some(Ok(msg)) = ws.next().await {
                if msg.to_text().is_ok_and(|t| t == "get_metrics") {
                    let _ = ws.send(Message::text(METRICS_JSON)).await;
                }
            }
        }
    });

    (format!("ws://{addr}/ws"), connections)
}

#[tokio::test]
async fn current_probe_connects_to_pre_header_agent_via_legacy_fallback() {
    let (base, connections) = spawn_fake_agent(FakeAgentMode::PreHeader).await;

    let ok = probe_once(&base, Some(CORRECT_TOKEN), DEADLINE)
        .await
        .expect("probe must reach a pre-header agent via the legacy fallback");

    assert_eq!(ok.hostname, HOSTNAME);
    assert_eq!(ok.carrier, TokenCarrier::LegacyQuery);
    assert!(ok.carrier.is_legacy(), "query carrier must read as legacy");
    assert_eq!(
        connections.load(Ordering::Relaxed),
        2,
        "expected the header attempt (closed) and then the query fallback"
    );
}

#[tokio::test]
async fn current_probe_still_refuses_wrong_token_on_both_carriers() {
    let (base, _connections) = spawn_fake_agent(FakeAgentMode::PreHeader).await;

    let err = probe_once(&base, Some(WRONG_TOKEN), DEADLINE)
        .await
        .expect_err("a wrong token must be refused on the header and query carriers alike");

    // Both carriers were refused the same way the incident presented,
    // with the contract's close-before-replying marker — and neither
    // token value leaks into the error.
    assert!(
        err.contains("agent closed the connection before replying"),
        "unexpected refusal error: {err}"
    );
    assert!(err.contains("closed"), "unexpected refusal error: {err}");
    assert!(
        !err.contains(WRONG_TOKEN),
        "probe error leaked the token: {err}"
    );
    assert!(
        !err.contains(CORRECT_TOKEN),
        "probe error leaked the correct token: {err}"
    );
}

#[tokio::test]
async fn current_probe_uses_header_carrier_with_header_capable_agent() {
    let (base, connections) = spawn_fake_agent(FakeAgentMode::HeaderOnly).await;

    let ok = probe_once(&base, Some(CORRECT_TOKEN), DEADLINE)
        .await
        .expect("probe must succeed on the header carrier");

    assert_eq!(ok.hostname, HOSTNAME);
    assert_eq!(ok.carrier, TokenCarrier::Header);
    assert!(!ok.carrier.is_legacy(), "header carrier is not legacy");
    assert_eq!(
        connections.load(Ordering::Relaxed),
        1,
        "a header-capable agent must not trigger an unnecessary fallback"
    );
}
