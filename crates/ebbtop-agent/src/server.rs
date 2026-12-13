//! ebbtop P3a: the agent's HTTP surface, in the library so tests can serve it.
//!
//! Routes:
//! * `GET  /ws`       — the existing token-gated WebSocket (unchanged).
//! * `GET  /healthz`  — the existing unauthenticated liveness probe.
//! * `POST /pair`     — exchange a pairing code for one client token.
//! * `POST /agent-upgrade` — 0.5.1: accept a signed release tarball and start
//!   exactly one transient unit running the packaged installer. Operator
//!   token only, off unless `EBBTOP_ALLOW_REMOTE_UPGRADE=1`.

use axum::{
    Json, Router,
    body::Body,
    extract::rejection::JsonRejection,
    extract::{ConnectInfo, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use std::net::SocketAddr;

use crate::pairing::{PAIR_PATH, PairError, PairRequest, PairResponse, now_ms};
use crate::state::AppState;
use crate::upgrade;
use crate::ws;

/// Longest `/pair` label persisted into `clients.json`, which is re-read on
/// every WebSocket upgrade: a huge label would live there forever.
const MAX_LABEL_CHARS: usize = 128;

/// Build the router. `main` serves it with `axum_server`; tests serve it on
/// an ephemeral loopback port, so what the tests exercise is the production
/// route table.
pub fn router(state: AppState) -> Router {
    Router::new()
        .route("/ws", get(ws::ws_handler))
        .route("/healthz", get(healthz))
        .route(PAIR_PATH, post(pair_handler))
        // No `DefaultBodyLimit` layer: `Body` is not one of the extractors
        // that layer applies to, so a limit here would be decorative. The cap
        // is enforced by `upgrade::read_body`, which reads the body itself and
        // refuses anything over `upgrade::MAX_ARCHIVE_BYTES` (a real release
        // asset is 2,657,408 bytes, well over axum's 2 MB extractor default).
        .route(upgrade::UPGRADE_PATH, post(agent_upgrade_handler))
        .with_state(state)
}

async fn healthz() -> StatusCode {
    StatusCode::OK
}

/// `POST /agent-upgrade` — a pushed agent upgrade.
///
/// The response is `202 {from_version, to_version, sha256, unit}` once one
/// transient unit is scheduled, or a named refusal. Every outcome is
/// journalled once inside [`upgrade::run`]; the token is never logged and
/// never echoed.
async fn agent_upgrade_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Body,
) -> Response {
    match upgrade::run(&state, &headers, body).await {
        Ok(reply) => accepted(reply),
        Err(refusal) => {
            let status =
                StatusCode::from_u16(refusal.status()).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
            no_store(status, serde_json::json!({ "error": refusal.reason() }))
        }
    }
}

/// `202` whose JSON is the first body chunk. The transient unit is started by
/// the body stream once that chunk has been handed to the transport, so the
/// reply cannot be lost to the installer stopping the agent: the handoff is an
/// event, not a two-second delay.
fn accepted(reply: upgrade::AcceptedReply) -> Response {
    let mut response = Response::new(reply.into_body());
    *response.status_mut() = StatusCode::ACCEPTED;
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

/// HTTP status for a refused exchange. The messages differ so the operator
/// can tell "you never ran --pair" from "wrong digits", and none of them
/// contains the code or the expected value.
fn status_for(e: PairError) -> StatusCode {
    match e {
        PairError::NoPendingCode => StatusCode::NOT_FOUND,
        PairError::WrongCode | PairError::Expired => StatusCode::FORBIDDEN,
        PairError::TooManyAttempts => StatusCode::TOO_MANY_REQUESTS,
        PairError::StateIo => StatusCode::INTERNAL_SERVER_ERROR,
    }
}

/// `POST /pair` — one exchange, one issued token.
///
/// The code is read from the JSON body only. It is not logged, not echoed in
/// an error, and not accepted from the query string (a `?code=` request has
/// no body field and is refused as a bad request). Requests are rate-limited
/// per source address and globally (the endpoint is unauthenticated by
/// design; the code is the credential), wrong guesses lock out only the
/// guessing source (see `pairing::PairingStore::exchange`), and the exchange
/// itself runs on the blocking pool because it does file I/O, which must
/// never stall the async metrics path.
async fn pair_handler(
    State(state): State<AppState>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    body: Result<Json<PairRequest>, JsonRejection>,
) -> Response {
    // Rate limit first and always (even for malformed bodies): a flood must
    // be cheap to refuse. A poisoned limiter denies rather than admits.
    let allowed = state
        .pair_rate
        .lock()
        .map(|mut rl| rl.allow(addr.ip(), std::time::Instant::now()))
        .unwrap_or(false);
    if !allowed {
        return no_store(
            StatusCode::TOO_MANY_REQUESTS,
            serde_json::json!({ "error": "too many pair requests; slow down" }),
        );
    }
    let Ok(Json(req)) = body else {
        return no_store(
            StatusCode::BAD_REQUEST,
            serde_json::json!({ "error": "bad pair request" }),
        );
    };
    if req
        .label
        .as_deref()
        .is_some_and(|l| l.chars().count() > MAX_LABEL_CHARS)
    {
        return no_store(
            StatusCode::BAD_REQUEST,
            serde_json::json!({ "error": "label too long" }),
        );
    }
    // One exchange at a time: two concurrent requests must not both consume
    // the same pending code. The exchange is blocking file I/O (fsync), so
    // run it on the blocking pool, not a runtime worker.
    let _guard = state.pair_lock.lock().await;
    let pairing = state.pairing.clone();
    let source = addr.ip();
    let code = req.code;
    let label = req.label;
    let outcome = tokio::task::spawn_blocking(move || {
        pairing.exchange(source, &code, label.as_deref(), now_ms())
    })
    .await;
    match outcome {
        Ok(Ok(rec)) => no_store(
            StatusCode::OK,
            serde_json::json!(PairResponse {
                token: rec.token,
                host: state.hostname.clone(),
                agent_version: state.agent_version.clone(),
                nonce: Some(state.boot_nonce.clone()),
                scope: rec.scope,
            }),
        ),
        Ok(Err(e)) => no_store(status_for(e), serde_json::json!({ "error": e.reason() })),
        // The blocking task itself died (join error): a 5xx that names
        // nothing about the code or the store contents.
        Err(_) => no_store(
            StatusCode::INTERNAL_SERVER_ERROR,
            serde_json::json!({ "error": "pair exchange failed" }),
        ),
    }
}

/// JSON response that a proxy must never cache: the body can carry a token.
fn no_store(status: StatusCode, body: serde_json::Value) -> Response {
    (status, [(header::CACHE_CONTROL, "no-store")], Json(body)).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refusal_statuses_are_distinct() {
        assert_eq!(status_for(PairError::NoPendingCode), StatusCode::NOT_FOUND);
        assert_eq!(status_for(PairError::WrongCode), StatusCode::FORBIDDEN);
        assert_eq!(status_for(PairError::Expired), StatusCode::FORBIDDEN);
        assert_eq!(
            status_for(PairError::TooManyAttempts),
            StatusCode::TOO_MANY_REQUESTS
        );
        assert_eq!(
            status_for(PairError::StateIo),
            StatusCode::INTERNAL_SERVER_ERROR
        );
    }
}
