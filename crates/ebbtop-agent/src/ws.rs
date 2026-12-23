//! WebSocket upgrade and per-connection handler (request-driven).

use axum::{
    extract::ws::{CloseFrame, Message, WebSocket, close_code},
    extract::{Query, State, WebSocketUpgrade},
    http::HeaderMap,
    response::Response,
};
use flate2::{Compression, write::GzEncoder};
use futures_util::StreamExt;
use once_cell::sync::OnceCell;
use std::collections::HashMap;
use std::io::Write;
use std::sync::atomic::{AtomicU64, Ordering};
use tokio::sync::Mutex;

use crate::metrics::{collect_disks, collect_fast_metrics, collect_processes_all};
use crate::proto::pb;
use crate::state::{AppState, AuthScope};

// Payloads at or below this many bytes are sent as-is; larger ones are gzipped.
const COMPRESSION_THRESHOLD: usize = 768;

// Reusable buffer for compression to avoid allocations
struct CompressionCache {
    processes_vec: Vec<pb::Process>,
}

impl CompressionCache {
    fn new() -> Self {
        Self {
            processes_vec: Vec::with_capacity(512), // Typical process count
        }
    }
}

static COMPRESSION_CACHE: OnceCell<Mutex<CompressionCache>> = OnceCell::new();

/// Which carrier a refused token arrived on, for the refusal journal line.
///
/// The header is authoritative (see `AppState::authenticate_carriers`), so a
/// present header token reports `header` even when a query token is also
/// present; whether the two differed cannot be derived from presence alone
/// and is never reconstructed from token material for a log line. A malformed
/// header outranks both. Never log the token or the URL itself.
fn refusal_carrier_kind(
    header_is_token: bool,
    header_malformed: bool,
    query_present: bool,
) -> &'static str {
    if header_malformed {
        "malformed"
    } else if header_is_token {
        "header"
    } else if query_present {
        "query"
    } else {
        "absent"
    }
}

/// At most one token-refusal journal line per minute, process-wide: a client
/// reconnecting in a loop (or a scanner) must not flood the journal.
const TOKEN_REFUSAL_JOURNAL_INTERVAL_MS: u64 = 60_000;
static LAST_TOKEN_REFUSAL_JOURNAL_MS: AtomicU64 = AtomicU64::new(0);

fn refusal_journal_due(last_ms: u64, now_ms: u64) -> bool {
    last_ms == 0 || now_ms.saturating_sub(last_ms) >= TOKEN_REFUSAL_JOURNAL_INTERVAL_MS
}

fn journal_token_refusal(kind: &str) {
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    loop {
        let last = LAST_TOKEN_REFUSAL_JOURNAL_MS.load(Ordering::Relaxed);
        if !refusal_journal_due(last, now_ms) {
            return;
        }
        if LAST_TOKEN_REFUSAL_JOURNAL_MS
            .compare_exchange(last, now_ms, Ordering::Relaxed, Ordering::Relaxed)
            .is_ok()
        {
            eprintln!("ebbtop-agent: ws token refused carrier={kind}");
            return;
        }
    }
}

pub async fn ws_handler(
    ws: WebSocketUpgrade,
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    // Tier A: the handshake `Authorization: Bearer` header is the carrier.
    // The `?token=` query parameter is refused from 0.5.4 on (the one-release
    // overlap is over); it is still read here so a query-only refusal is
    // journalled under its own carrier kind and operators can see stale
    // clients in journalctl. The scope decision itself is unchanged, and a
    // refusal keeps the original disposition: complete the upgrade, then close.
    let bearer = crate::upgrade::bearer_token(&headers);
    let query_token = q.get("token").map(String::as_str);
    let Some(scope) = state.authenticate_carriers(bearer, query_token) else {
        journal_token_refusal(refusal_carrier_kind(
            matches!(bearer, crate::upgrade::Bearer::Token(_)),
            matches!(bearer, crate::upgrade::Bearer::Malformed),
            query_token.is_some(),
        ));
        // Explicit refusal disposition, same upgrade-then-close shape old
        // clients depend on: a Policy close naming only the refusal, never
        // any token material.
        return ws.on_upgrade(|mut socket| async move {
            let _ = socket
                .send(Message::Close(Some(CloseFrame {
                    code: close_code::POLICY,
                    reason: "token refused".into(),
                })))
                .await;
            let _ = socket.close().await;
        });
    };
    // Inbound protocol messages are a handful of bytes (the longest is a
    // `get_process_metrics:<pid>` text frame); cap far above that so an
    // authenticated peer cannot park 64 MiB buffers per message.
    let ws = ws.max_message_size(16 * 1024).max_frame_size(16 * 1024);
    ws.on_upgrade(move |socket| handle_socket(socket, state, scope))
}

/// Per-PID cache limits: entries older than MAX_AGE are swept on every
/// insert and the map is capped at MAX_ENTRIES (oldest evicted first), so a
/// client walking PIDs cannot grow agent memory without bound.
const PER_PID_CACHE_MAX_AGE: std::time::Duration = std::time::Duration::from_secs(60);
const PER_PID_CACHE_MAX_ENTRIES: usize = 64;

/// Serve a per-PID request from a TTL cache, collecting on miss. One home
/// for the logic that get_process_metrics and get_journal_entries used to
/// duplicate ~50 lines apiece.
async fn respond_per_pid_cached<T, Fut>(
    socket: &mut WebSocket,
    cache: &Mutex<HashMap<u32, crate::state::CacheEntry<T>>>,
    pid: u32,
    ttl: std::time::Duration,
    request_name: &str,
    collect: impl FnOnce() -> Fut,
) where
    T: serde::Serialize + Clone,
    Fut: std::future::Future<Output = Result<T, String>>,
{
    {
        let cache = cache.lock().await;
        if let Some(entry) = cache.get(&pid)
            && entry.is_fresh(ttl)
            && let Some(v) = entry.get()
        {
            let _ = send_json(socket, v).await;
            return;
        }
    }
    match collect().await {
        Ok(resp) => {
            {
                let mut cache = cache.lock().await;
                cache.retain(|_, e| e.at.is_some_and(|t| t.elapsed() < PER_PID_CACHE_MAX_AGE));
                while cache.len() >= PER_PID_CACHE_MAX_ENTRIES {
                    let oldest = cache.iter().min_by_key(|(_, e)| e.at).map(|(k, _)| *k);
                    match oldest {
                        Some(k) => cache.remove(&k),
                        None => break,
                    };
                }
                cache
                    .entry(pid)
                    .or_insert_with(crate::state::CacheEntry::new)
                    .set(resp.clone());
            }
            let _ = send_json(socket, &resp).await;
        }
        Err(err) => {
            let error_response = serde_json::json!({
                "error": err,
                "request": request_name,
                "pid": pid
            });
            let _ = send_json(socket, &error_response).await;
        }
    }
}

/// One journal line per refused request class per connection.
///
/// The reply is still per request — a client blocked on a detail reply must
/// get an answer for each one — but the audit line is sampled. A paired client
/// that keeps asking (an older build, or one whose stored scope is stale)
/// produces one refusal per second, which is ~86k lines a day and drowns the
/// agent's own journal. `kill:` is deliberately NOT memoized: it is a
/// deliberate action rather than a loop, and each attempt belongs in the
/// operator's audit.
#[derive(Default)]
struct RefusalMemo {
    detail: bool,
    journal: bool,
    observations: bool,
}

impl RefusalMemo {
    /// True the first time this connection refuses `kind`; false afterwards.
    /// An unknown class is always journaled (fail open: never lose an audit
    /// line for a request class added later without touching this).
    fn first(&mut self, kind: &str) -> bool {
        let slot = match kind {
            "detail" => &mut self.detail,
            "journal" => &mut self.journal,
            "observations" => &mut self.observations,
            _ => return true,
        };
        !std::mem::replace(slot, true)
    }
}

/// The reply body for a read-only refusal, and the journal line to write when
/// this connection has not journaled `kind` yet. Split from the send so the
/// sampling rule is testable without a socket.
fn refusal(kind: &str, text: &str, memo: &mut RefusalMemo) -> (serde_json::Value, Option<String>) {
    let body = serde_json::json!({
        "error": crate::kill::ERR_READ_ONLY_SCOPE,
        "request": kind,
    });
    let line = memo
        .first(kind)
        .then(|| crate::kill::journal_scope_refusal(kind, text));
    (body, line)
}

async fn refuse_read_only(socket: &mut WebSocket, kind: &str, text: &str, memo: &mut RefusalMemo) {
    let (body, line) = refusal(kind, text, memo);
    let _ = send_json(socket, &body).await;
    if let Some(line) = line {
        crate::kill::journal_line(&line);
    }
}

async fn handle_socket(mut socket: WebSocket, state: AppState, scope: AuthScope) {
    state
        .client_count
        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    // Per connection, so a reconnect journals its first refusal again: the
    // sampling is about one session's noise, not about hiding a recurring one.
    let mut memo = RefusalMemo::default();
    while let Some(Ok(msg)) = socket.next().await {
        match msg {
            Message::Text(ref text) if text == "get_metrics" => {
                let m = collect_fast_metrics(&state).await;
                let _ = send_json(&mut socket, &m).await;
            }
            Message::Text(ref text) if text == "get_disks" => {
                let d = collect_disks(&state).await;
                let _ = send_json(&mut socket, &d).await;
            }
            Message::Text(ref text) if text == "get_container_labels" => {
                // Additive JSON control plane, like disks. Read-only tokens
                // get it: it carries container names and images, no process
                // detail, no argv, no environment.
                //
                // The collection is cached for 30 s and the cache stores a
                // failure as an empty map, so a host without a container
                // runtime costs one stat and a broken one cannot become an
                // error loop. Source precedence lives in `containers::collect`.
                let cached = {
                    let cache = state.cache_container_labels.lock().await;
                    cache
                        .is_fresh(crate::containers::TTL)
                        .then(|| cache.get().cloned())
                        .flatten()
                };
                // Never hold the lock across the exec: two clients asking at
                // once each pay for one list, which is cheaper than a reply
                // serialised behind someone else's subprocess.
                let labels = match cached {
                    Some(v) => v,
                    None => {
                        let fresh = crate::containers::collect().await;
                        state.cache_container_labels.lock().await.set(fresh.clone());
                        fresh
                    }
                };
                let _ = send_json(&mut socket, &labels).await;
            }
            Message::Text(ref text) if text == crate::observations::QUERY => {
                // Additive JSON control plane, like `get_container_labels`,
                // but **operator token only**: recorded observations name
                // processes and workloads that may already have exited, which
                // is the same class of thing detail and journal expose and
                // both of those refuse for a read-only token (see
                // `AuthScope::allows_observations`). The refusal is the same
                // stable, code-free `read-only token scope` reason.
                //
                // Reading the file is blocking I/O over up to 16 MiB, so it
                // runs on the blocking pool: the metrics path must never
                // wait behind a reply that parses a whole hour of records.
                if !scope.allows_observations() {
                    refuse_read_only(&mut socket, "observations", text, &mut memo).await;
                    continue;
                }
                let path = state.observations_path();
                let recording = state
                    .spike_record
                    .load(std::sync::atomic::Ordering::Relaxed);
                let version = state.agent_version.clone();
                let reply = tokio::task::spawn_blocking(move || {
                    crate::observations::read_reply(&path, recording, &version)
                })
                .await;
                match reply {
                    Ok(reply) => {
                        let _ = send_json(&mut socket, &reply).await;
                    }
                    Err(_) => {
                        // The blocking task itself died. Answer with a fixed
                        // string that names nothing about the file.
                        let body = serde_json::json!({
                            "error": "spike observations unavailable",
                            "request": "observations",
                        });
                        let _ = send_json(&mut socket, &body).await;
                    }
                }
            }
            Message::Text(ref text) if text == "get_processes" => {
                let payload = collect_processes_all(&state).await;

                // Get cached buffers. The Vec capacity is preserved across
                // calls (with_capacity(512) seeds it, then we swap-back after
                // encode so the allocation outlives any single request).
                let cache = COMPRESSION_CACHE.get_or_init(|| Mutex::new(CompressionCache::new()));
                let mut cache = cache.lock().await;

                cache.processes_vec.clear();
                cache
                    .processes_vec
                    .extend(payload.top_processes.into_iter().map(|p| {
                        pb::Process {
                            pid: p.pid,
                            name: p.name,
                            cpu_usage: p.cpu_usage,
                            mem_bytes: p.mem_bytes,
                            user: p.user,
                            state: p.state,
                            start_time_ms: p.start_time_ms,
                            cgroup: p.cgroup,
                            io_read_bps: p.io_read_bps,
                            io_write_bps: p.io_write_bps,
                            gpu: p
                                .gpu
                                .into_iter()
                                .map(|g| pb::ProcessGpu {
                                    device_index: g.device_index,
                                    sm_pct: g.sm_pct,
                                    mem_pct: g.mem_pct,
                                    vram_bytes: g.vram_bytes,
                                })
                                .collect(),
                        }
                    }));

                // Move the populated Vec into the proto, encode, then move it
                // BACK into the cache so the next call reuses the same heap
                // allocation. The previous code did `mem::take(...)` here but
                // then dropped `pb` (and the Vec along with it), leaving the
                // cache holding an empty zero-capacity Vec — defeating the
                // whole point of `with_capacity(512)`.
                let mut pb = pb::Processes {
                    process_count: payload.process_count as u64,
                    rows: std::mem::take(&mut cache.processes_vec),
                    sampled_at_ms: payload.sampled_at_ms,
                };

                let mut buf = Vec::with_capacity(8 * 1024);
                let encode_result = prost::Message::encode(&pb, &mut buf);
                // Restore the (now-encoded-from) Vec to the cache before pb is
                // dropped. We `take` it out of pb to leave that field empty,
                // and the next request will `.clear()` before refilling.
                cache.processes_vec = std::mem::take(&mut pb.rows);
                // The encoded buffer is self-contained: release the cache
                // BEFORE the sends. Holding the process-wide guard across
                // `socket.send` let one stalled client (unwritten TCP buffer)
                // block every other connection's get_processes indefinitely.
                drop(cache);

                if encode_result.is_err() {
                    let _ = socket.send(Message::Close(None)).await;
                } else if buf.len() <= COMPRESSION_THRESHOLD {
                    let _ = socket.send(Message::Binary(buf)).await;
                } else {
                    // Create a new encoder for each message to ensure proper gzip headers
                    let mut encoder =
                        GzEncoder::new(Vec::with_capacity(buf.len()), Compression::fast());
                    match encoder.write_all(&buf).and_then(|_| encoder.finish()) {
                        Ok(compressed) => {
                            let _ = socket.send(Message::Binary(compressed)).await;
                        }
                        Err(_) => {
                            let _ = socket.send(Message::Binary(buf)).await;
                        }
                    }
                }
            }
            Message::Text(ref text) if text.starts_with("get_process_metrics:") => {
                if !scope.allows_process_detail() {
                    refuse_read_only(&mut socket, "detail", text, &mut memo).await;
                    continue;
                }
                if let Some(pid_str) = text.strip_prefix("get_process_metrics:")
                    && let Ok(pid) = pid_str.parse::<u32>()
                {
                    respond_per_pid_cached(
                        &mut socket,
                        &state.cache_process_metrics,
                        pid,
                        std::time::Duration::from_millis(250),
                        "get_process_metrics",
                        || crate::metrics::collect_process_metrics(pid, &state),
                    )
                    .await;
                }
            }
            Message::Text(ref text) if text.starts_with("get_journal_entries:") => {
                if !scope.allows_journal() {
                    refuse_read_only(&mut socket, "journal", text, &mut memo).await;
                    continue;
                }
                if let Some(pid_str) = text.strip_prefix("get_journal_entries:")
                    && let Ok(pid) = pid_str.parse::<u32>()
                {
                    respond_per_pid_cached(
                        &mut socket,
                        &state.cache_journal_entries,
                        pid,
                        std::time::Duration::from_secs(1),
                        "get_journal_entries",
                        || crate::metrics::collect_journal_entries(pid),
                    )
                    .await;
                }
            }
            // ebbtop: Phase 2 kill. Exact grammar `kill:<pid>:<start_time_ms>:<TERM|INT>`;
            // near-misses are refused (with a journal line), not silently ignored.
            // ebbtop P3a: a token issued by `/pair` is read-only and never
            // reaches the kill path — but the attempt is still journalled, so
            // the operator's audit covers every kill-shaped frame.
            Message::Text(ref text) if text == "kill" || text.starts_with("kill:") => {
                let out = if scope.allows_kill() {
                    crate::kill::handle_kill_request(text)
                } else {
                    let out = crate::types::KillOutcome {
                        ok: false,
                        pid: 0,
                        signal: String::new(),
                        error: Some(crate::kill::ERR_READ_ONLY_SCOPE.to_string()),
                    };
                    crate::kill::journal_line(&crate::kill::journal_read_only_refusal(text));
                    out
                };
                let _ = send_json(&mut socket, &out).await;
            }
            Message::Close(_) => break,
            _ => {}
        }
    }
    state
        .client_count
        .fetch_sub(1, std::sync::atomic::Ordering::Relaxed);
}

// Small, cheap gzip for larger payloads; send text for small.
async fn send_json<T: serde::Serialize>(ws: &mut WebSocket, value: &T) -> Result<(), axum::Error> {
    let json = serde_json::to_string(value).expect("serialize");
    if json.len() <= COMPRESSION_THRESHOLD {
        return ws.send(Message::Text(json)).await;
    }
    let mut enc = GzEncoder::new(Vec::new(), Compression::fast());
    enc.write_all(json.as_bytes()).ok();
    let bin = enc.finish().unwrap_or_else(|_| json.into_bytes());
    ws.send(Message::Binary(bin)).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use prost::Message as ProstMessage;
    use sysinfo::System;

    /// Connect with the Tier A `Authorization: Bearer` header carrier. The
    /// query carrier is refused from 0.5.4 on, so normal test connections
    /// present the token here.
    async fn ws_connect_auth(
        addr: std::net::SocketAddr,
        token: Option<&str>,
    ) -> tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>
    {
        use tokio_tungstenite::tungstenite::client::IntoClientRequest;
        let mut req = format!("ws://{addr}/ws").into_client_request().unwrap();
        if let Some(t) = token {
            req.headers_mut()
                .insert("Authorization", format!("Bearer {t}").parse().unwrap());
        }
        tokio_tungstenite::connect_async(req).await.unwrap().0
    }

    #[tokio::test]
    async fn test_process_list_not_empty() {
        // Initialize system data first to ensure we have processes
        let mut sys = System::new_all();
        sys.refresh_all();

        // Create state and put the refreshed system in it
        let state = AppState::new();
        {
            let mut sys_lock = state.sys.lock().await;
            *sys_lock = sys;
        }

        // Get processes directly using the collection function
        let processes = collect_processes_all(&state).await;

        // Convert to protobuf message format
        let cache = COMPRESSION_CACHE.get_or_init(|| Mutex::new(CompressionCache::new()));
        let mut cache = cache.lock().await;

        // Reuse process vector to build the list
        cache.processes_vec.clear();
        cache
            .processes_vec
            .extend(processes.top_processes.into_iter().map(|p| {
                pb::Process {
                    pid: p.pid,
                    name: p.name,
                    cpu_usage: p.cpu_usage,
                    mem_bytes: p.mem_bytes,
                    user: p.user,
                    state: p.state,
                    start_time_ms: p.start_time_ms,
                    cgroup: p.cgroup,
                    io_read_bps: p.io_read_bps,
                    io_write_bps: p.io_write_bps,
                    gpu: p
                        .gpu
                        .into_iter()
                        .map(|g| pb::ProcessGpu {
                            device_index: g.device_index,
                            sm_pct: g.sm_pct,
                            mem_pct: g.mem_pct,
                            vram_bytes: g.vram_bytes,
                        })
                        .collect(),
                }
            }));

        // Create the protobuf message
        let pb = pb::Processes {
            process_count: processes.process_count as u64,
            rows: cache.processes_vec.clone(),
            sampled_at_ms: processes.sampled_at_ms,
        };

        // Test protobuf encoding/decoding
        let mut buf = Vec::new();
        prost::Message::encode(&pb, &mut buf).expect("Failed to encode protobuf");
        let decoded = pb::Processes::decode(buf.as_slice()).expect("Failed to decode protobuf");

        // Print debug info
        println!("Process count: {}", pb.process_count);
        println!("Process vector length: {}", pb.rows.len());
        println!("Encoded size: {} bytes", buf.len());
        println!("Decoded process count: {}", decoded.rows.len());

        // Print first few processes if available
        for (i, process) in pb.rows.iter().take(5).enumerate() {
            println!(
                "Process {}: {} (PID: {}) CPU: {:.1}% MEM: {} bytes",
                i + 1,
                process.name,
                process.pid,
                process.cpu_usage,
                process.mem_bytes
            );
        }

        // Validate
        assert!(!pb.rows.is_empty(), "Process list should not be empty");
        assert!(
            pb.process_count > 0,
            "Process count should be greater than 0"
        );
        assert_eq!(
            pb.process_count as usize,
            pb.rows.len(),
            "Process count mismatch with actual rows"
        );
    }

    // ---- Read-only refusal sampling -------------------------------------

    #[test]
    fn refusal_carrier_kind_names_the_presented_carrier() {
        // (header_is_token, header_malformed, query_present)
        assert_eq!(refusal_carrier_kind(true, false, false), "header");
        // Both present: the authoritative header carrier is the journal kind.
        assert_eq!(refusal_carrier_kind(true, false, true), "header");
        assert_eq!(refusal_carrier_kind(false, false, true), "query");
        assert_eq!(refusal_carrier_kind(false, false, false), "absent");
        // A malformed header outranks any query token.
        assert_eq!(refusal_carrier_kind(false, true, true), "malformed");
        assert_eq!(refusal_carrier_kind(false, true, false), "malformed");
        assert_eq!(refusal_carrier_kind(true, true, true), "malformed");
    }

    #[test]
    fn refusal_journal_is_due_at_most_once_per_minute() {
        assert!(refusal_journal_due(0, 1_000), "first refusal journals");
        assert!(!refusal_journal_due(1_000, 1_000));
        assert!(!refusal_journal_due(1_000, 1_000 + 59_999));
        assert!(refusal_journal_due(1_000, 1_000 + 60_000));
        assert!(refusal_journal_due(1_000, 1_000 + 3_600_000));
    }

    /// A refused token completes the upgrade, then closes with an explicit
    /// Policy frame naming only the refusal — never a token or URL.
    #[tokio::test]
    async fn a_refused_token_closes_with_policy_and_reason() {
        use std::net::SocketAddr;
        use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;

        let dir = tempfile::tempdir().unwrap();
        let mut state = AppState::with_pairing_dir(dir.path());
        state.auth_token = Some("manual-operator-token-for-tests".into());
        let app = crate::server::router(state);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(
                listener,
                app.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .await;
        });

        let mut ws = ws_connect_auth(addr, Some("wrong")).await;
        let frame = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            futures_util::StreamExt::next(&mut ws),
        )
        .await
        .expect("close frame timed out")
        .expect("stream ended before the close frame")
        .expect("ws error");
        match frame {
            tokio_tungstenite::tungstenite::Message::Close(Some(close)) => {
                assert_eq!(close.code, CloseCode::Policy);
                assert_eq!(&*close.reason, "token refused");
            }
            other => panic!("expected a Policy close frame, got {other:?}"),
        }
    }

    /// The client matches on these strings, so they cannot drift apart.
    #[test]
    fn refusal_and_scope_strings_match_the_client() {
        assert_eq!(
            crate::kill::ERR_READ_ONLY_SCOPE,
            ebbtop_core::client::ERR_READ_ONLY_SCOPE
        );
        assert_eq!(
            crate::pairing::SCOPE_READ_ONLY,
            ebbtop_core::client::SCOPE_READ_ONLY
        );
    }

    #[test]
    fn refusal_memo_samples_one_line_per_class_and_keeps_every_reply() {
        let mut memo = RefusalMemo::default();
        let mut replies = 0;
        let mut journaled: Vec<String> = Vec::new();
        for _ in 0..86 {
            let (body, line) = refusal("detail", "get_process_metrics:4242", &mut memo);
            assert_eq!(body["error"], crate::kill::ERR_READ_ONLY_SCOPE);
            replies += 1;
            if let Some(l) = line {
                journaled.push(l);
            }
        }
        assert_eq!(replies, 86, "every request still gets its reply");
        assert_eq!(
            journaled.len(),
            1,
            "one audit line per class per connection"
        );
        assert!(journaled[0].contains("get_process_metrics:4242"));

        // A second class journals its own first line, then stops too.
        assert!(
            refusal("journal", "get_journal_entries:4242", &mut memo)
                .1
                .is_some()
        );
        assert!(
            refusal("journal", "get_journal_entries:4242", &mut memo)
                .1
                .is_none()
        );
        assert!(
            refusal("detail", "get_process_metrics:9", &mut memo)
                .1
                .is_none()
        );

        // The #137 observation query is a third refusal class with the same
        // stable body and its own one-line-per-connection audit.
        let (body, line) = refusal("observations", crate::observations::QUERY, &mut memo);
        assert_eq!(body["error"], crate::kill::ERR_READ_ONLY_SCOPE);
        assert_eq!(body["request"], "observations");
        let line = line.expect("the first observations refusal journals");
        assert!(line.contains("ebbtop observations request"), "{line}");
        assert!(!line.contains("token="), "{line}");

        // An unknown class is never sampled away (a future class fails open).
        assert!(refusal("future", "x", &mut memo).1.is_some());
        assert!(refusal("future", "x", &mut memo).1.is_some());
    }

    /// The whole path over one real WebSocket: N detail polls and M journal
    /// polls on one read-only connection answer every request and leave one
    /// journal line per class.
    #[tokio::test]
    async fn a_read_only_connection_replies_per_request_and_journals_per_class() {
        use futures_util::SinkExt;
        use std::net::SocketAddr;
        use tokio_tungstenite::tungstenite::Message as TMsg;

        let dir = tempfile::tempdir().unwrap();
        let mut state = AppState::with_pairing_dir(dir.path());
        state.auth_token = Some("manual-operator-token-for-tests".into());
        // Exactly what `/pair` issues: a read-only credential.
        let rec = state.pairing.issue(Some("laptop")).unwrap();
        let app = crate::server::router(state);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(
                listener,
                app.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .await;
        });

        let mut ws = ws_connect_auth(addr, Some(&rec.token)).await;
        // Start from an empty sink: other tests journal through it too.
        let _ = crate::kill::test_journal::take();

        const DETAIL: usize = 6;
        const JOURNAL: usize = 3;
        for _ in 0..DETAIL {
            ws.send(TMsg::Text("get_process_metrics:4242".into()))
                .await
                .unwrap();
        }
        for _ in 0..JOURNAL {
            ws.send(TMsg::Text("get_journal_entries:4242".into()))
                .await
                .unwrap();
        }
        for i in 0..(DETAIL + JOURNAL) {
            let frame = tokio::time::timeout(
                std::time::Duration::from_secs(5),
                futures_util::StreamExt::next(&mut ws),
            )
            .await
            .unwrap_or_else(|_| panic!("reply {i} timed out"))
            .expect("stream ended early")
            .expect("ws error");
            let text = frame.into_text().expect("text frame");
            let v: serde_json::Value = serde_json::from_str(&text).unwrap();
            assert_eq!(v["error"], crate::kill::ERR_READ_ONLY_SCOPE, "reply {i}");
        }

        let lines: Vec<String> = crate::kill::test_journal::take()
            .into_iter()
            .filter(|l| l.contains(":4242"))
            .collect();
        assert_eq!(lines.len(), 2, "one line per request class, got {lines:?}");
        assert!(
            lines.iter().any(|l| l.contains("ebbtop detail request")),
            "{lines:?}"
        );
        assert!(
            lines.iter().any(|l| l.contains("ebbtop journal request")),
            "{lines:?}"
        );
    }

    /// The #137 read path over a real WebSocket: the operator is answered
    /// with the observation schema, a paired read-only token is refused with
    /// the stable code-free reason, and a wrong or absent token is closed
    /// before it can ask at all. The refusal journal line carries the request
    /// text, never the credential.
    #[tokio::test]
    async fn spike_observations_answer_the_operator_and_refuse_a_paired_token() {
        use futures_util::SinkExt;
        use std::net::SocketAddr;
        use tokio_tungstenite::tungstenite::Message as TMsg;

        /// A reply may be gzipped text; either way the body is JSON.
        fn body(frame: TMsg) -> String {
            use std::io::Read;
            match frame {
                TMsg::Text(t) => t.to_string(),
                TMsg::Binary(b) => {
                    let mut s = String::new();
                    flate2::read::GzDecoder::new(&b[..])
                        .read_to_string(&mut s)
                        .expect("gzip reply");
                    s
                }
                other => panic!("unexpected frame: {other:?}"),
            }
        }

        let dir = tempfile::tempdir().unwrap();
        let mut state = AppState::with_pairing_dir(dir.path());
        state.auth_token = Some("manual-operator-token-for-tests".into());
        state
            .spike_record
            .store(false, std::sync::atomic::Ordering::Relaxed);
        let rec = state.pairing.issue(Some("laptop")).unwrap();
        // Seed one sample so the reply exercises the file reader, not just
        // the scope check. `spike_record` stays off: status is independent
        // of whether the file already holds history.
        {
            let mut seed =
                crate::observations::ServerRecorder::new(state.observations_path()).unwrap();
            seed.record_rows(
                1_000,
                &[crate::recorder::SampleRow {
                    pid: 7,
                    start_ticks: 111,
                    comm: "burner".into(),
                    workload: "host".into(),
                    cpu_ticks: 100,
                    rss_kb: 2048,
                }],
            )
            .unwrap();
            seed.finish().unwrap();
        }
        let app = crate::server::router(state);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(
                listener,
                app.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .await;
        });

        // Operator: the full reply, with the schema marker and the record.
        let mut ws = ws_connect_auth(addr, Some("manual-operator-token-for-tests")).await;
        ws.send(TMsg::Text(crate::observations::QUERY.into()))
            .await
            .unwrap();
        let frame = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            futures_util::StreamExt::next(&mut ws),
        )
        .await
        .expect("operator reply timed out")
        .expect("operator stream ended")
        .expect("operator ws error");
        let v: serde_json::Value = serde_json::from_str(&body(frame)).unwrap();
        assert_eq!(v["schema"], crate::observations::SCHEMA);
        assert_eq!(v["recording"], "off");
        assert_eq!(v["records"][0]["pid"], 7);
        assert_eq!(v["identities"][0]["comm"], "burner");
        drop(ws);

        // Paired read-only token: refused, same reason as detail and journal.
        let mut ws = ws_connect_auth(addr, Some(&rec.token)).await;
        ws.send(TMsg::Text(crate::observations::QUERY.into()))
            .await
            .unwrap();
        let frame = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            futures_util::StreamExt::next(&mut ws),
        )
        .await
        .expect("paired reply timed out")
        .expect("paired stream ended")
        .expect("paired ws error");
        let v: serde_json::Value = serde_json::from_str(&body(frame)).unwrap();
        assert_eq!(v["error"], crate::kill::ERR_READ_ONLY_SCOPE);
        assert_eq!(v["request"], "observations");
        drop(ws);

        // Wrong header and absent tokens: the upgrade completes and closes,
        // with no reply a client could mistake for observations.
        let mut streams = vec![
            ws_connect_auth(addr, Some("wrong")).await,
            tokio_tungstenite::connect_async(format!("ws://{addr}/ws"))
                .await
                .expect("connect for the refusal path")
                .0,
        ];
        for ws in &mut streams {
            let _ = ws.send(TMsg::Text(crate::observations::QUERY.into())).await;
            let next = tokio::time::timeout(
                std::time::Duration::from_secs(5),
                futures_util::StreamExt::next(ws),
            )
            .await;
            match next {
                Ok(Some(Ok(TMsg::Text(t)))) => {
                    panic!("an unauthenticated peer must not be answered: {t}")
                }
                Ok(Some(Ok(TMsg::Binary(b)))) => {
                    panic!("an unauthenticated peer must not be answered: {b:?}")
                }
                _ => {}
            }
        }
    }
}
