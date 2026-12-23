//! Wire format of the patched socktop_agent (see agent/socktop_agent).
//!
//! Request/response over one WebSocket, one request in flight at a time:
//! - `get_metrics`   -> JSON `Metrics`, gzipped as a binary frame when large
//! - `get_disks`     -> JSON `Vec<DiskInfo>`, same framing
//! - `get_processes` -> protobuf `Processes`, gzipped when large
//! - `get_process_metrics:<pid>` -> JSON `ProcessMetricsResponse` (or
//!   `{"error": ..., "request": "get_process_metrics", "pid": N}` when the
//!   pid is gone), same JSON framing. Client polls it at 1 s only while a
//!   pid is selected (see client.rs); the decode maps the error shape to
//!   `None` so a dying process does not drop the connection.
//! - `kill:<pid>:<start_time_ms>:<TERM|INT>` (Phase 2, on demand only, queued
//!   on the same connection) -> JSON `KillResult`
//!
//! Fields marked "ebbtop" extend the original socktop protocol. They are
//! `#[serde(default)]` / proto3 defaults so a legacy agent still decodes
//! (with empty user/state, `sampled_at_ms == 0` and `start_time_ms == 0`).

use std::collections::HashMap;
use std::io::Read;

use serde::Deserialize;

#[derive(Debug, Clone, Deserialize, PartialEq)]
pub struct DiskInfo {
    pub name: String,
    pub total: u64,
    pub available: u64,
    #[serde(default)]
    pub temperature: Option<f32>,
    #[serde(default)]
    pub is_partition: bool,
}

/// Read-only labels for one `libpod-<id>` workload. Host data, never
/// localized; every field defaults so an older agent, or an agent whose
/// container runtime is absent, decodes with no labels at all.
#[derive(Debug, Clone, Default, Deserialize, PartialEq)]
pub struct ContainerLabel {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub image: String,
    /// Container creation time, unix seconds. 0 when the agent did not report
    /// it, which is also what a label from an older agent decodes to.
    #[serde(default)]
    pub created: u64,
}

#[derive(Debug, Clone, Default, Deserialize, PartialEq)]
pub struct ContainerLabels {
    /// Full container id, without the `libpod-` prefix.
    #[serde(default)]
    pub labels: HashMap<String, ContainerLabel>,
    #[serde(default)]
    pub cached_at: u64,
    /// Which agent-side source answered (`"podman"` or `"db"`), empty when none
    /// could. Diagnostic only: nothing in the client branches on it, and it is
    /// defaulted so an agent without the field still decodes.
    #[serde(default)]
    pub source: String,
}

/// Additive control-plane request, served from the agent's read-only metadata.
pub fn encode_container_labels_request() -> &'static str {
    "get_container_labels"
}

pub fn decode_container_labels(f: Frame<'_>) -> anyhow::Result<ContainerLabels> {
    json(f)
}

/// Cumulative byte counters since boot, per interface.
#[derive(Debug, Clone, Deserialize, PartialEq)]
pub struct NetworkInfo {
    pub name: String,
    pub received: u64,
    pub transmitted: u64,
}

#[derive(Debug, Clone, Deserialize, PartialEq)]
pub struct GpuMetrics {
    pub name: String,
    pub utilization_gpu_pct: u32,
    pub mem_used_bytes: u64,
    pub mem_total_bytes: u64,
    /// ebbtop: edge temperature in °C. Optional so an older agent's
    /// payload (without the field) still decodes.
    #[serde(default)]
    pub temperature_c: Option<f32>,
    /// ebbtop: agent-side device index (NVML index; 0 from single-GPU
    /// paths). Defaults to 0 so an older agent's payload (without the
    /// field) still decodes as the first GPU.
    #[serde(default)]
    pub index: u32,
}

impl GpuMetrics {
    /// History key for this GPU: `"{index}:{name}"`. Two identical-model
    /// GPUs share a name but never an index, so keying on the name alone
    /// would merge their rings (see `history.rs`); the index keeps them
    /// apart while the name keeps a device whose index is reused by a
    /// different model from inheriting the old model's history. Shared
    /// by `history.rs` (insertion) and the GUI (lookup) so the two
    /// cannot drift.
    pub fn history_key(&self) -> String {
        format!("{}:{}", self.index, self.name)
    }
}

/// ebbtop: cumulative bytes since boot for one whole disk.
#[derive(Debug, Clone, Deserialize, PartialEq)]
pub struct DiskIo {
    pub name: String,
    pub read_bytes: u64,
    pub written_bytes: u64,
}

#[derive(Debug, Clone, Deserialize, PartialEq)]
pub struct Metrics {
    /// Agent epoch ms when this snapshot was collected.
    pub sampled_at_ms: u64,
    pub cpu_total: f32,
    pub cpu_per_core: Vec<f32>,
    pub mem_total: u64,
    pub mem_used: u64,
    pub swap_total: u64,
    pub swap_used: u64,
    pub hostname: String,
    #[serde(default)]
    pub cpu_temp_c: Option<f32>,
    #[serde(default)]
    pub disks: Vec<DiskInfo>,
    #[serde(default)]
    pub networks: Vec<NetworkInfo>,
    #[serde(default)]
    pub gpus: Option<Vec<GpuMetrics>>,
    /// ebbtop.
    #[serde(default)]
    pub load_avg: Option<[f64; 3]>,
    /// ebbtop.
    #[serde(default)]
    pub uptime_s: Option<u64>,
    /// ebbtop.
    #[serde(default)]
    pub disk_io: Vec<DiskIo>,
    /// ebbtop: CPU model string the agent read from `/proc/cpuinfo`
    /// (`model name`). None on a legacy agent, a non-Linux agent or an
    /// unreadable /proc — the GUI then shows the type label alone.
    #[serde(default)]
    pub cpu_model: Option<String>,
    /// ebbtop P3a: the agent build that produced this frame, e.g. "0.2.8".
    /// None from an agent that predates the field; the client then shows the
    /// version as unknown rather than inventing one.
    #[serde(default)]
    pub agent_version: Option<String>,
    /// ebbtop P3a: the agent's random per-boot nonce, the same value the
    /// discovery responder returns. A change means the agent restarted.
    #[serde(default)]
    pub boot_nonce: Option<String>,
    /// ebbtop 0.5.1: the architecture the agent runs on
    /// (`std::env::consts::ARCH`, e.g. "x86_64"). None from an agent that
    /// predates the field, and the client then shows the upgrade notice
    /// instead of guessing which agent package a host needs.
    #[serde(default)]
    pub arch: Option<String>,
}

/// One device's GPU sample for a process (proto `ProcessGpu`, field 11 of
/// `Process`). Mirrors the agent's generated type; `device_index` matches
/// `GpuMetrics.index` (G0/G1 panel labels).
#[derive(Clone, PartialEq, prost::Message)]
pub struct ProcessGpu {
    #[prost(uint32, tag = "1")]
    pub device_index: u32,
    /// 0..100; mean of NVML samples since the last query. Absent if no sample.
    #[prost(optional, float, tag = "2")]
    pub sm_pct: Option<f32>,
    /// 0..100; same window as `sm_pct`.
    #[prost(optional, float, tag = "3")]
    pub mem_pct: Option<f32>,
    /// `usedGpuMemory` for this pid on this device; absent if null.
    #[prost(optional, uint64, tag = "4")]
    pub vram_bytes: Option<u64>,
}

#[derive(Clone, PartialEq, prost::Message)]
pub struct Process {
    #[prost(uint32, tag = "1")]
    pub pid: u32,
    #[prost(string, tag = "2")]
    pub name: String,
    /// Share of total machine CPU, 0..100 (btop default, not per core).
    #[prost(float, tag = "3")]
    pub cpu_usage: f32,
    /// RSS bytes.
    #[prost(uint64, tag = "4")]
    pub mem_bytes: u64,
    /// ebbtop: owner name.
    #[prost(string, tag = "5")]
    pub user: String,
    /// ebbtop: state, e.g. "Sleeping".
    #[prost(string, tag = "6")]
    pub state: String,
    /// ebbtop: agent epoch ms when the process started (PID-reuse guard
    /// for Phase 2 kill). 0 = unpatched agent.
    #[prost(uint64, tag = "7")]
    pub start_time_ms: u64,
    /// ebbtop: cgroup path the process runs in, e.g.
    /// "/user.slice/user-1000.slice/user@1000.service/app.slice/atlas-db.service/libpod-payload-<id>".
    /// Empty on a legacy agent or a platform without cgroups. The client
    /// decides how to group; see `view::workload_key`.
    #[prost(string, tag = "8")]
    pub cgroup: String,
    /// ebbtop: block-layer read bytes/sec over the agent's last IO
    /// window (5s cadence). Absent = unavailable (unreadable counter,
    /// first sample, counter reset, or a pre-IO agent), never zero.
    #[prost(optional, uint64, tag = "9")]
    pub io_read_bps: Option<u64>,
    /// ebbtop: block-layer write bytes/sec, same window and absence
    /// semantics as `io_read_bps`.
    #[prost(optional, uint64, tag = "10")]
    pub io_write_bps: Option<u64>,
    /// ebbtop: per-device GPU samples (NVIDIA/Linux only; empty otherwise).
    #[prost(message, repeated, tag = "11")]
    pub gpu: Vec<ProcessGpu>,
}

#[derive(Clone, PartialEq, prost::Message)]
pub struct Processes {
    #[prost(uint64, tag = "1")]
    pub process_count: u64,
    #[prost(message, repeated, tag = "2")]
    pub rows: Vec<Process>,
    /// ebbtop: agent epoch ms when rows were collected. 0 = legacy agent.
    #[prost(uint64, tag = "3")]
    pub sampled_at_ms: u64,
}

#[derive(Debug, Clone, Deserialize, PartialEq)]
pub struct ThreadInfo {
    pub tid: u32,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub cpu_time_user: u64,
    #[serde(default)]
    pub cpu_time_system: u64,
    #[serde(default)]
    pub status: String,
}

/// One process from `get_process_metrics:<pid>`. Mirrors the agent's
/// `DetailedProcessInfo` (agent/socktop_agent/src/types.rs). `child_processes`
/// is one level only and `threads` is one entry per task; the detail pane
/// shows the top entries of each.
/// All but `pid` default so an older agent's payload still decodes.
#[derive(Debug, Clone, Default, Deserialize, PartialEq)]
pub struct DetailedProcessInfo {
    pub pid: u32,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub command: String,
    #[serde(default)]
    pub cpu_usage: f32,
    #[serde(default)]
    pub mem_bytes: u64,
    #[serde(default)]
    pub virtual_mem_bytes: u64,
    #[serde(default)]
    pub shared_mem_bytes: Option<u64>,
    #[serde(default)]
    pub thread_count: u32,
    #[serde(default)]
    pub fd_count: Option<u32>,
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub parent_pid: Option<u32>,
    #[serde(default)]
    pub user_id: u32,
    #[serde(default)]
    pub group_id: u32,
    /// Unix seconds when the process started (sysinfo).
    #[serde(default)]
    pub start_time: u64,
    /// CPU microseconds.
    #[serde(default)]
    pub cpu_time_user: u64,
    /// CPU microseconds.
    #[serde(default)]
    pub cpu_time_system: u64,
    #[serde(default)]
    pub read_bytes: Option<u64>,
    #[serde(default)]
    pub write_bytes: Option<u64>,
    #[serde(default)]
    pub working_directory: Option<String>,
    #[serde(default)]
    pub executable_path: Option<String>,
    #[serde(default)]
    pub child_processes: Vec<DetailedProcessInfo>,
    #[serde(default)]
    pub threads: Vec<ThreadInfo>,
}

#[derive(Debug, Clone, Deserialize, PartialEq)]
pub struct ProcessMetricsResponse {
    pub process: DetailedProcessInfo,
    /// Agent epoch seconds when this snapshot was collected (cache hits keep
    /// it). The client multiplies by 1000 for the history ring clock.
    #[serde(default)]
    pub cached_at: u64,
}

/// Text request the client sends to poll one pid. Built from a `u32` so the
/// agent's `pid_str.parse::<u32>()` can never fail.
pub fn encode_process_metrics_request(pid: u32) -> String {
    format!("get_process_metrics:{pid}")
}

/// Raw frame payload as received.
pub enum Frame<'a> {
    Text(&'a str),
    Binary(&'a [u8]),
}

const GZIP_MAGIC: [u8; 2] = [0x1f, 0x8b];
/// Refuse to inflate past this; a full process list is ~10-100 KB.
const MAX_INFLATED: u64 = 32 * 1024 * 1024;

fn maybe_gunzip(b: &[u8]) -> anyhow::Result<std::borrow::Cow<'_, [u8]>> {
    if b.len() >= 2 && b[..2] == GZIP_MAGIC {
        // Start small and let the Vec grow under the take() limit. The
        // previous 4x-compressed-size pre-allocation let a hostile frame
        // pick an immediate ~256 MiB allocation (tungstenite caps messages
        // at 64 MiB) before a byte was decompressed; real frames are
        // 10-100 KB compressed, so the growth cost is a few reallocs.
        let mut out = Vec::with_capacity(64 * 1024);
        flate2::read::GzDecoder::new(b)
            .take(MAX_INFLATED + 1)
            .read_to_end(&mut out)?;
        anyhow::ensure!(out.len() as u64 <= MAX_INFLATED, "inflated frame too large");
        Ok(out.into())
    } else {
        Ok(b.into())
    }
}

fn json<T: serde::de::DeserializeOwned>(f: Frame<'_>) -> anyhow::Result<T> {
    match f {
        Frame::Text(s) => Ok(serde_json::from_str(s)?),
        Frame::Binary(b) => Ok(serde_json::from_slice(&maybe_gunzip(b)?)?),
    }
}

fn raw_value(f: Frame<'_>) -> anyhow::Result<serde_json::Value> {
    match f {
        Frame::Text(s) => Ok(serde_json::from_str(s)?),
        Frame::Binary(b) => Ok(serde_json::from_slice(&maybe_gunzip(b)?)?),
    }
}

pub fn decode_metrics(f: Frame<'_>) -> anyhow::Result<Metrics> {
    json(f)
}

pub fn decode_disks(f: Frame<'_>) -> anyhow::Result<Vec<DiskInfo>> {
    json(f)
}

pub fn decode_processes(f: Frame<'_>) -> anyhow::Result<Processes> {
    match f {
        Frame::Text(s) => anyhow::bail!("expected protobuf process frame, got text: {:.80}", s),
        Frame::Binary(b) => Ok(<Processes as prost::Message>::decode(&*maybe_gunzip(b)?)?),
    }
}

/// Decode a `get_process_metrics` reply. `Ok(None)` is the agent's
/// `{"error": "Process N not found", ...}` shape (pid died between list and
/// detail poll): callers treat it as "no detail for this pid", not an error,
/// so it never drops the connection.
/// Redact again on decode. The agent already redacts its own output, but an
/// older agent or a hostile one must not be able to put a secret-shaped value
/// into the detail inspector.
fn redact_detail(d: &mut DetailedProcessInfo) {
    d.command = crate::redact::redact_secrets(&d.command);
    for child in &mut d.child_processes {
        redact_detail(child);
    }
}

/// A `get_process_metrics` reply, with the read-only refusal kept apart from
/// "this pid has no detail". A client that cannot tell them apart either
/// polls forever (one refusal per second) or treats a scope problem as a dead
/// pid and shows an empty pane.
#[derive(Debug, Clone)]
pub enum DetailReply {
    Detail(Box<ProcessMetricsResponse>),
    /// The pid died between the list and the poll (or never existed).
    NotFound,
    /// The agent refused on scope; the string is its own reason.
    Refused(String),
}

pub fn decode_detail_reply(f: Frame<'_>) -> anyhow::Result<DetailReply> {
    let v = raw_value(f)?;
    if let Ok(mut resp) = serde_json::from_value::<ProcessMetricsResponse>(v.clone()) {
        redact_detail(&mut resp.process);
        return Ok(DetailReply::Detail(Box::new(resp)));
    }
    if let Some(err) = v.get("error").and_then(|e| e.as_str()) {
        // Only the scope refusal is its own variant; "Process N not found" and
        // any other error is the dead-pid case both callers already handle.
        // Matching the reason (rather than a request echo) keeps this working
        // if a future agent renames the request label.
        return Ok(if err == crate::client::ERR_READ_ONLY_SCOPE {
            DetailReply::Refused(err.to_string())
        } else {
            DetailReply::NotFound
        });
    }
    anyhow::bail!("unexpected process detail response: {:.200}", v.to_string())
}

pub fn decode_process_detail(f: Frame<'_>) -> anyhow::Result<Option<ProcessMetricsResponse>> {
    Ok(match decode_detail_reply(f)? {
        DetailReply::Detail(d) => Some(*d),
        DetailReply::NotFound | DetailReply::Refused(_) => None,
    })
}

/// Signal for a Phase 2 kill request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KillSignal {
    Term,
    Int,
}

impl KillSignal {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Term => "TERM",
            Self::Int => "INT",
        }
    }
}

/// An on-demand kill job. The client sends it between ticks on the same
/// connection (one request in flight), never per-tick.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KillJob {
    pub pid: u32,
    /// Agent epoch ms when the process started, as last seen in the table.
    pub start_time_ms: u64,
    pub signal: KillSignal,
}

/// Exact request grammar: `kill:<pid>:<start_time_ms>:<TERM|INT>`.
pub fn format_kill_request(pid: u32, start_time_ms: u64, signal: KillSignal) -> String {
    format!("kill:{pid}:{start_time_ms}:{}", signal.as_str())
}

/// Agent reply to a kill request (JSON text frame, same framing rules as
/// metrics; `error` is a short stable reason, token never included).
#[derive(Debug, Clone, Deserialize, PartialEq)]
pub struct KillResult {
    pub ok: bool,
    pub pid: u32,
    #[serde(default)]
    pub signal: String,
    #[serde(default)]
    pub error: Option<String>,
}

pub fn decode_kill(f: Frame<'_>) -> anyhow::Result<KillResult> {
    json(f)
}

// ---- Spike observations (issue #137) -------------------------------------
//
// Additive control-plane call served by an opt-in agent recorder. It is
// version-gated on the client side exactly like `get_container_labels`: an
// agent that predates it does not know the text and sends no reply at all.
// The contract (including every refusal and limit the UI must show) is
// `docs/spike-observations.md`; the authoritative reply structs are
// `crates/ebbtop-agent/src/observations.rs`.

/// Reply schema marker. Bumped only for a breaking reply change.
pub const SPIKE_OBSERVATIONS_SCHEMA: &str = "ebbtop.spike_observations/1";

/// The two retention bounds, reported so a client never guesses which one
/// shaped the data it is looking at.
#[derive(Debug, Clone, Default, Deserialize, PartialEq, Eq)]
pub struct SpikeBounds {
    #[serde(default)]
    pub max_span_ms: i64,
    #[serde(default)]
    pub max_bytes: u64,
}

/// What the observation file actually covers. `gaps` are pairs of adjacent
/// sample timestamps more than 2 s apart: a tick in which nothing was at
/// \>= 0.5 % CPU leaves no timestamp at all, so it appears as a gap rather
/// than as empty evidence.
#[derive(Debug, Clone, Default, Deserialize, PartialEq, Eq)]
pub struct SpikeCoverage {
    #[serde(default)]
    pub first_ts_ms: Option<i64>,
    #[serde(default)]
    pub last_ts_ms: Option<i64>,
    /// Distinct sample timestamps retained.
    #[serde(default)]
    pub ticks: u64,
    #[serde(default)]
    pub gaps: Vec<[i64; 2]>,
}

/// One process incarnation. Identity is `(boot_id, pid, start_ticks)`, so a
/// recycled pid is a different identity and inherits nothing from the one
/// before it; the GUI must therefore never key rows on pid alone.
#[derive(Debug, Clone, Default, Deserialize, PartialEq, Eq)]
pub struct SpikeIdentity {
    #[serde(default)]
    pub boot_id: String,
    #[serde(default)]
    pub pid: u32,
    #[serde(default)]
    pub start_ticks: u64,
    #[serde(default)]
    pub comm: String,
    #[serde(default)]
    pub workload: String,
    #[serde(default)]
    pub first_ts_ms: i64,
    #[serde(default)]
    pub last_ts_ms: i64,
    #[serde(default)]
    pub samples: u64,
    /// Largest CPU-tick delta between two consecutive samples of *this*
    /// identity, with the window it was measured over. `None` when the
    /// identity has fewer than two usable samples — never a fabricated rate
    /// across another incarnation.
    #[serde(default)]
    pub peak_delta_ticks: Option<u64>,
    #[serde(default)]
    pub peak_elapsed_ms: Option<u64>,
    #[serde(default)]
    pub rss_kb_first: u64,
    #[serde(default)]
    pub rss_kb_last: u64,
}

impl SpikeIdentity {
    /// The strongest peak as percent of one CPU core, derived from the two
    /// reported fields. `None` when the agent could not measure a rate
    /// (fewer than two samples) or the window is empty.
    ///
    /// Linux reports 100 ticks per second, so `delta ticks / elapsed s / 100`
    /// is cores; times 100 is percent of one core. This is a derivation of
    /// reported values, never a smoothed or invented sample.
    pub fn peak_percent_one_core(&self) -> Option<f64> {
        match (self.peak_delta_ticks, self.peak_elapsed_ms) {
            (Some(d), Some(e)) if e > 0 => Some(d as f64 * 1000.0 / e as f64),
            _ => None,
        }
    }
}

/// One stored sample. Exactly the eight fields the #94 prototype proved;
/// arguments, environment and cwd are never stored.
#[derive(Debug, Clone, Default, Deserialize, PartialEq, Eq)]
pub struct SpikeRecord {
    #[serde(default)]
    pub ts_ms: i64,
    #[serde(default)]
    pub boot_id: String,
    #[serde(default)]
    pub pid: u32,
    #[serde(default)]
    pub start_ticks: u64,
    #[serde(default)]
    pub comm: String,
    #[serde(default)]
    pub workload: String,
    #[serde(default)]
    pub cpu_ticks: u64,
    #[serde(default)]
    pub rss_kb: u64,
}

/// The `get_spike_observations` reply. Every field is optional on the decode
/// side (`#[serde(default)]` throughout), so an older client decodes a newer
/// agent and a newer client decodes an older reply without guessing.
#[derive(Debug, Clone, Default, Deserialize, PartialEq, Eq)]
pub struct SpikeObservations {
    #[serde(default)]
    pub schema: String,
    #[serde(default)]
    pub agent_version: String,
    /// `"on"` or `"off"` — the switch, not whether the file has rows.
    #[serde(default)]
    pub recording: String,
    #[serde(default)]
    pub boot_id: String,
    #[serde(default)]
    pub bounds: SpikeBounds,
    #[serde(default)]
    pub coverage: SpikeCoverage,
    /// Per-identity summaries over the whole file, strongest peak first.
    #[serde(default)]
    pub identities: Vec<SpikeIdentity>,
    /// The most recent records in file order.
    #[serde(default)]
    pub records: Vec<SpikeRecord>,
    #[serde(default)]
    pub records_total: u64,
    #[serde(default)]
    pub records_truncated: bool,
    #[serde(default)]
    pub records_unreadable: u64,
}

impl SpikeObservations {
    /// The switch is on; an older reply with no `recording` field is off.
    pub fn recording_on(&self) -> bool {
        self.recording == "on"
    }
}

/// Additive control-plane request; the exact literal the agent matches.
pub fn encode_spike_observations_request() -> &'static str {
    "get_spike_observations"
}

/// A decoded reply, with the two agent error shapes kept apart from data.
#[derive(Debug, Clone, PartialEq)]
pub enum SpikeReply {
    Data(Box<SpikeObservations>),
    /// The agent refused on scope; the string is its own stable reason.
    Refused(String),
    /// The agent answered with a non-scope error (for example the blocking
    /// read task died). Carries only the fixed reason the agent sent.
    Unavailable(String),
}

/// Decode a `get_spike_observations` reply. The error check runs before the
/// data decode on purpose: every data field is defaulted, so an `{"error":…}`
/// object would otherwise decode as an empty (but successful) observation.
pub fn decode_spike_observations(f: Frame<'_>) -> anyhow::Result<SpikeReply> {
    let v = raw_value(f)?;
    let serde_json::Value::Object(ref map) = v else {
        anyhow::bail!(
            "expected a spike observations object, got {:.80}",
            v.to_string()
        );
    };
    if let Some(err) = map.get("error").and_then(|e| e.as_str()) {
        return Ok(if err == crate::client::ERR_READ_ONLY_SCOPE {
            SpikeReply::Refused(err.to_string())
        } else {
            SpikeReply::Unavailable(err.to_string())
        });
    }
    let reply: SpikeObservations = serde_json::from_value(v)?;
    Ok(SpikeReply::Data(Box::new(reply)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::{Compression, write::GzEncoder};
    use prost::Message;
    use std::io::Write;

    fn gz(b: &[u8]) -> Vec<u8> {
        let mut e = GzEncoder::new(Vec::new(), Compression::fast());
        e.write_all(b).unwrap();
        e.finish().unwrap()
    }

    const METRICS: &str = r#"{"sampled_at_ms":1762500000123,"cpu_total":12.5,"cpu_per_core":[10.0,15.0],
      "mem_total":1000,"mem_used":250,"swap_total":0,"swap_used":0,"hostname":"host-lab",
      "cpu_temp_c":null,"disks":[],"networks":[{"name":"eth0","received":10,"transmitted":20}],
      "top_processes":[],"gpus":null}"#;

    #[test]
    fn metrics_text_and_gzip_decode_identically() {
        let a = decode_metrics(Frame::Text(METRICS)).unwrap();
        let b = decode_metrics(Frame::Binary(&gz(METRICS.as_bytes()))).unwrap();
        assert_eq!(a, b);
        assert_eq!(a.sampled_at_ms, 1762500000123);
        assert_eq!(a.networks[0].transmitted, 20);
        assert_eq!(a.load_avg, None); // unpatched agent
        assert!(a.disk_io.is_empty());
    }

    /// The `METRICS` fixture above predates `cpu_model`; it must keep
    /// decoding, with the field defaulting to None (legacy agent).
    #[test]
    fn metrics_without_cpu_model_decodes_legacy() {
        assert!(
            !METRICS.contains("cpu_model"),
            "fixture must stay legacy-shaped"
        );
        let m = decode_metrics(Frame::Text(METRICS)).unwrap();
        assert_eq!(m.cpu_model, None);
        // Same for an agent that explicitly sends null.
        let explicit = METRICS.replace(r#""gpus":null}"#, r#""gpus":null,"cpu_model":null}"#);
        assert_eq!(
            decode_metrics(Frame::Text(&explicit)).unwrap().cpu_model,
            None
        );
    }

    /// P3a: a frame from an agent that predates the identity fields still
    /// decodes, with both defaulting to None; a frame that carries them
    /// decodes them. This is the additive-wire contract for the metrics
    /// frame (the discovery/pair payloads have their own pinned fixtures).
    #[test]
    fn metrics_agent_identity_is_additive() {
        assert!(!METRICS.contains("agent_version"));
        assert!(!METRICS.contains("boot_nonce"));
        let legacy = decode_metrics(Frame::Text(METRICS)).unwrap();
        assert_eq!(legacy.agent_version, None);
        assert_eq!(legacy.boot_nonce, None);

        // Explicit nulls decode the same way.
        let nulls = METRICS.replace(
            r#""gpus":null}"#,
            r#""gpus":null,"agent_version":null,"boot_nonce":null}"#,
        );
        let m = decode_metrics(Frame::Text(&nulls)).unwrap();
        assert_eq!(m.agent_version, None);
        assert_eq!(m.boot_nonce, None);

        // A P3a agent supplies both.
        let patched = METRICS.replace(
            r#""gpus":null}"#,
            r#""gpus":null,"agent_version":"0.2.8","boot_nonce":"00112233445566778899aabbccddeeff"}"#,
        );
        let m = decode_metrics(Frame::Text(&patched)).unwrap();
        assert_eq!(m.agent_version.as_deref(), Some("0.2.8"));
        assert_eq!(
            m.boot_nonce.as_deref(),
            Some("00112233445566778899aabbccddeeff")
        );
    }

    /// 0.5.1: `arch` is the second additive identity field. An older agent
    /// sends none (None), an older client ignores it, and a 0.5.1 agent
    /// supplies `std::env::consts::ARCH`. The push refuses to guess when it
    /// is absent.
    #[test]
    fn metrics_arch_is_additive() {
        assert!(!METRICS.contains("arch"));
        let legacy = decode_metrics(Frame::Text(METRICS)).unwrap();
        assert_eq!(legacy.arch, None);

        let explicit = METRICS.replace(r#""gpus":null}"#, r#""gpus":null,"arch":null}"#);
        assert_eq!(decode_metrics(Frame::Text(&explicit)).unwrap().arch, None);

        let patched = METRICS.replace(r#""gpus":null}"#, r#""gpus":null,"arch":"x86_64"}"#);
        assert_eq!(
            decode_metrics(Frame::Text(&patched))
                .unwrap()
                .arch
                .as_deref(),
            Some("x86_64")
        );
    }

    #[test]
    fn cpu_model_decodes_when_present() {
        let s = METRICS.replace(
            r#""gpus":null}"#,
            r#""gpus":null,"cpu_model":"Intel(R) Core(TM) i7-9750H CPU @ 2.60GHz"}"#,
        );
        let m = decode_metrics(Frame::Text(&s)).unwrap();
        assert_eq!(
            m.cpu_model.as_deref(),
            Some("Intel(R) Core(TM) i7-9750H CPU @ 2.60GHz")
        );
    }

    // ---- Hostile-decode edges: the agent (or a man in the middle on the
    // plain-ws transport) controls every frame, so a truncated, corrupt, or
    // oversized one must return Err, never panic and never allocate
    // attacker-scaled memory.

    /// A gzip stream that ends mid-file (agent died mid-send) is an error.
    #[test]
    fn truncated_gzip_is_an_error_not_a_panic() {
        let full = gz(METRICS.as_bytes());
        for chop in [1, 4, 16] {
            let cut = &full[..full.len() - chop];
            assert!(
                decode_metrics(Frame::Binary(cut)).is_err(),
                "truncating {chop} bytes must fail"
            );
        }
    }

    /// Flipped bytes inside the compressed data (CRC mismatch) are an error.
    #[test]
    fn corrupt_gzip_body_is_an_error() {
        let mut bad = gz(METRICS.as_bytes());
        let mid = bad.len() / 2;
        bad[mid] ^= 0xff;
        assert!(decode_metrics(Frame::Binary(&bad)).is_err());
    }

    /// A highly compressible frame far past [`MAX_INFLATED`] is refused by
    /// the take() cap, and the refusal must not first allocate the inflated
    /// size (the old compressed*4 pre-allocation let the frame pick an
    /// immediate ~256 MiB allocation).
    #[test]
    fn gzip_bomb_past_the_cap_is_refused() {
        let bomb = vec![b'a'; MAX_INFLATED as usize + 1024];
        // Best compression keeps the fixture small: a 20,000x+ ratio is
        // exactly what an attacker would send.
        let mut e = GzEncoder::new(Vec::new(), Compression::best());
        e.write_all(&bomb).unwrap();
        let small = e.finish().unwrap();
        assert!(
            small.len() < 64 * 1024,
            "fixture must stay small: {}",
            small.len()
        );
        let err = decode_metrics(Frame::Binary(&small))
            .expect_err("a frame inflating past MAX_INFLATED must be refused");
        assert!(err.to_string().contains("too large"), "{err}");
    }

    /// A large but legal frame (under the cap) still decodes after the
    /// pre-allocation clamp, so the fix cost real frames nothing.
    #[test]
    fn large_but_legal_gzip_still_decodes() {
        let big = format!(
            r#"{{"sampled_at_ms":1762500000123,"cpu_total":12.5,"cpu_per_core":[10.0],"mem_total":1000,"mem_used":250,"swap_total":0,"swap_used":0,"hostname":"{}","cpu_temp_c":null,"disks":[],"networks":[],"top_processes":[],"gpus":null}}"#,
            "k".repeat(600_000)
        );
        let m = decode_metrics(Frame::Binary(&gz(big.as_bytes())))
            .expect("a 600 KB hostname frame is legal");
        assert_eq!(m.hostname.len(), 600_000);
    }

    /// A protobuf frame that ends mid-field is an error.
    #[test]
    fn truncated_protobuf_is_an_error_not_a_panic() {
        let mut buf = Vec::new();
        <Processes as prost::Message>::encode(
            &Processes {
                process_count: 2,
                rows: vec![Process {
                    pid: 1,
                    name: "worker".into(),
                    ..Default::default()
                }],
                sampled_at_ms: 1_700_000_000_000,
            },
            &mut buf,
        )
        .unwrap();
        for chop in [1, 5, 20] {
            let cut = &buf[..buf.len().saturating_sub(chop).max(1)];
            assert!(
                decode_processes(Frame::Binary(cut)).is_err(),
                "truncating {chop} bytes must fail"
            );
        }
    }

    /// A string field carrying invalid UTF-8 (binary frames skip the ws
    /// UTF-8 validation text frames get) is an error, not a panic.
    #[test]
    fn protobuf_invalid_utf8_name_is_an_error() {
        // Field 2 (rows), wire type 2: tag 0x12, len 3, then bytes that are
        // not valid UTF-8 (\xff\xfe plus a nul).
        let frame = [0x12u8, 0x03, 0xff, 0xfe, 0x00];
        assert!(decode_processes(Frame::Binary(&frame)).is_err());
    }

    /// Random garbage is refused cleanly; structurally valid-but-empty
    /// frames decode to their defaults (an empty payload is a legal
    /// protobuf message, so that is decode behavior, not an error).
    #[test]
    fn garbage_binary_frames_are_errors() {
        assert!(decode_processes(Frame::Binary(&[0xff, 0xff, 0xff])).is_err());
        let empty = decode_processes(Frame::Binary(&[])).unwrap();
        assert_eq!(empty.rows.len(), 0);
        // [8,150,1] is a legal process_count=150 with no rows: it decodes.
        let ok = decode_processes(Frame::Binary(&[0x08, 0x96, 0x01])).unwrap();
        assert_eq!(ok.process_count, 150);
        assert_eq!(ok.rows.len(), 0);
    }

    /// Wrong JSON types (a hostile agent or a typo'd shim) are errors.
    #[test]
    fn wrong_json_types_are_errors() {
        let s = METRICS.replace(
            r#""sampled_at_ms":1762500000123"#,
            r#""sampled_at_ms":"not-a-number""#,
        );
        assert!(decode_metrics(Frame::Text(&s)).is_err());
        let s = METRICS.replace(r#""mem_total":1000"#, r#""mem_total":-1"#);
        assert!(decode_metrics(Frame::Text(&s)).is_err());
        let s = METRICS.replace(
            r#""networks":["#,
            r#""networks":"not-an-array","disks_x":[],"_x":["#,
        );
        assert!(decode_metrics(Frame::Text(&s)).is_err());
    }

    #[test]
    fn patched_metrics_fields() {
        let s = METRICS.replace(r#""gpus":null}"#,
            r#""gpus":null,"load_avg":[0.5,0.6,0.7],"uptime_s":3600,"disk_io":[{"name":"nvme0n1","read_bytes":1024,"written_bytes":2048}]}"#);
        let m = decode_metrics(Frame::Text(&s)).unwrap();
        assert_eq!(m.load_avg, Some([0.5, 0.6, 0.7]));
        assert_eq!(m.uptime_s, Some(3600));
        assert_eq!(m.disk_io[0].written_bytes, 2048);
    }

    #[test]
    fn gpu_metrics_temp_is_optional() {
        let with = METRICS.replace(r#""gpus":null}"#,
            r#""gpus":[{"name":"NVIDIA GeForce GTX 1650","utilization_gpu_pct":37,"mem_used_bytes":1073741824,"mem_total_bytes":4294967296,"temperature_c":56.0}]}"#);
        let m = decode_metrics(Frame::Text(&with)).unwrap();
        let g = &m.gpus.as_ref().unwrap()[0];
        assert_eq!(g.utilization_gpu_pct, 37);
        assert_eq!(g.temperature_c, Some(56.0));

        // An older agent omits the field entirely: still decodes.
        let without = METRICS.replace(r#""gpus":null}"#,
            r#""gpus":[{"name":"NVIDIA GeForce GTX 1650","utilization_gpu_pct":37,"mem_used_bytes":1,"mem_total_bytes":2}]}"#);
        let m = decode_metrics(Frame::Text(&without)).unwrap();
        assert_eq!(m.gpus.unwrap()[0].temperature_c, None);
    }

    /// Multi-GPU: `index` is additive like `temperature_c`. An older agent
    /// omits it and the GPU decodes as index 0 (the first GPU, the only one
    /// such an agent reports); a multi-GPU agent supplies distinct indices
    /// for identical-model devices, and `history_key` keeps them apart.
    #[test]
    fn gpu_metrics_index_is_additive_and_keys_history() {
        let without = METRICS.replace(r#""gpus":null}"#,
            r#""gpus":[{"name":"NVIDIA GeForce GTX 1650","utilization_gpu_pct":37,"mem_used_bytes":1,"mem_total_bytes":2}]}"#);
        let m = decode_metrics(Frame::Text(&without)).unwrap();
        let g = &m.gpus.as_ref().unwrap()[0];
        assert_eq!(g.index, 0);
        assert_eq!(g.history_key(), "0:NVIDIA GeForce GTX 1650");

        let with = METRICS.replace(r#""gpus":null}"#,
            r#""gpus":[{"name":"NVIDIA GeForce RTX 4070","utilization_gpu_pct":10,"mem_used_bytes":1,"mem_total_bytes":2,"temperature_c":40.0,"index":0},{"name":"NVIDIA GeForce RTX 4070","utilization_gpu_pct":90,"mem_used_bytes":2,"mem_total_bytes":2,"temperature_c":70.0,"index":1}]}"#);
        let m = decode_metrics(Frame::Text(&with)).unwrap();
        let gpus = m.gpus.as_ref().unwrap();
        assert_eq!(gpus.len(), 2);
        assert_eq!(gpus[0].index, 0);
        assert_eq!(gpus[1].index, 1);
        assert_eq!(gpus[0].history_key(), "0:NVIDIA GeForce RTX 4070");
        assert_eq!(gpus[1].history_key(), "1:NVIDIA GeForce RTX 4070");
        assert_ne!(gpus[0].history_key(), gpus[1].history_key());
    }

    #[test]
    fn processes_round_trip_plain_and_gzip() {
        let p = Processes {
            process_count: 1,
            rows: vec![Process {
                pid: 42,
                name: "btop".into(),
                cpu_usage: 3.5,
                mem_bytes: 4096,
                user: "svc-user".into(),
                state: "Sleeping".into(),
                start_time_ms: 1_700_000_002_500,
                cgroup: "/user.slice/user-1000.slice/user@1000.service/app.slice/atlas-db.service"
                    .into(),
                io_read_bps: Some(1024),
                io_write_bps: None,
                gpu: vec![ProcessGpu {
                    device_index: 1,
                    sm_pct: Some(42.5),
                    mem_pct: Some(7.0),
                    vram_bytes: Some(392_167_424),
                }],
            }],
            sampled_at_ms: 99,
        };
        let raw = p.encode_to_vec();
        assert_eq!(decode_processes(Frame::Binary(&raw)).unwrap(), p);
        assert_eq!(decode_processes(Frame::Binary(&gz(&raw))).unwrap(), p);
        // Tag 11 round-trips: the decoded row carries the GPU entry verbatim.
        let decoded = decode_processes(Frame::Binary(&raw)).unwrap();
        assert_eq!(decoded.rows[0].gpu.len(), 1);
        assert_eq!(decoded.rows[0].gpu[0].device_index, 1);
        assert_eq!(decoded.rows[0].gpu[0].sm_pct, Some(42.5));
        assert_eq!(decoded.rows[0].gpu[0].vram_bytes, Some(392_167_424));
    }

    /// A payload without field 11 (legacy agent) decodes to an empty `gpu`
    /// vec, and a `ProcessGpu` with absent optional fields decodes with
    /// `None` sm/mem/vram — never a fabricated zero.
    #[test]
    fn process_gpu_field_11_is_additive_and_optionals_stay_absent() {
        let legacy = Processes {
            process_count: 1,
            rows: vec![Process {
                pid: 7,
                name: "x".into(),
                cpu_usage: 1.0,
                mem_bytes: 2,
                user: String::new(),
                state: String::new(),
                start_time_ms: 0,
                cgroup: String::new(),
                io_read_bps: None,
                io_write_bps: None,
                gpu: Vec::new(),
            }],
            sampled_at_ms: 0,
        };
        assert!(legacy.rows[0].gpu.is_empty());
        // Encode then decode: no field 11 bytes are emitted for the empty vec.
        let raw = legacy.encode_to_vec();
        let decoded = decode_processes(Frame::Binary(&raw)).unwrap();
        assert!(decoded.rows[0].gpu.is_empty());

        let with_gpu = Processes {
            process_count: 1,
            rows: vec![Process {
                pid: 8,
                name: "y".into(),
                cpu_usage: 0.0,
                mem_bytes: 1,
                user: String::new(),
                state: String::new(),
                start_time_ms: 0,
                cgroup: String::new(),
                io_read_bps: None,
                io_write_bps: None,
                gpu: vec![ProcessGpu {
                    device_index: 0,
                    sm_pct: None,
                    mem_pct: Some(3.0),
                    vram_bytes: None,
                }],
            }],
            sampled_at_ms: 1,
        };
        let decoded = decode_processes(Frame::Binary(&with_gpu.encode_to_vec())).unwrap();
        assert_eq!(decoded.rows[0].gpu.len(), 1);
        assert_eq!(decoded.rows[0].gpu[0].sm_pct, None);
        assert_eq!(decoded.rows[0].gpu[0].mem_pct, Some(3.0));
        assert_eq!(decoded.rows[0].gpu[0].vram_bytes, None);
    }

    /// Bytes as an unpatched agent would send them (fields 1-4 only).
    #[test]
    fn unpatched_agent_processes_decode_with_defaults() {
        #[derive(Clone, PartialEq, prost::Message)]
        struct OldProcess {
            #[prost(uint32, tag = "1")]
            pid: u32,
            #[prost(string, tag = "2")]
            name: String,
            #[prost(float, tag = "3")]
            cpu_usage: f32,
            #[prost(uint64, tag = "4")]
            mem_bytes: u64,
        }
        #[derive(Clone, PartialEq, prost::Message)]
        struct OldProcesses {
            #[prost(uint64, tag = "1")]
            process_count: u64,
            #[prost(message, repeated, tag = "2")]
            rows: Vec<OldProcess>,
        }
        let old = OldProcesses {
            process_count: 1,
            rows: vec![OldProcess {
                pid: 7,
                name: "x".into(),
                cpu_usage: 1.0,
                mem_bytes: 2,
            }],
        };
        let p = decode_processes(Frame::Binary(&old.encode_to_vec())).unwrap();
        assert_eq!(p.rows[0].pid, 7);
        assert_eq!(p.rows[0].user, "");
        assert_eq!(p.sampled_at_ms, 0);
        assert_eq!(p.rows[0].start_time_ms, 0); // unpatched agent: kill unsupported
        // Issue #106: fields 9 and 10 are optional and additive, so an agent
        // that predates them sends nothing and the client must degrade to "no
        // IO column", not to a zero rate and not to a decode failure.
        assert_eq!(p.rows[0].io_read_bps, None);
        assert_eq!(p.rows[0].io_write_bps, None);
        assert!(p.rows[0].gpu.is_empty()); // field 11 predates this agent
    }

    /// The two claims an IO cell can make must stay distinguishable on the
    /// wire: a readable counter that did not move is `Some(0)` ("0 B/s" on
    /// screen), and a counter the kernel refused is absent (`None`, an em
    /// dash). Issue #106 acceptance depends on the second never being encoded
    /// as the first.
    #[test]
    fn io_zero_rate_and_unavailable_rate_are_different_wire_values() {
        let idle = Process {
            pid: 9,
            name: "idle".into(),
            cpu_usage: 0.0,
            mem_bytes: 1,
            user: "svc-user".into(),
            state: "Sleeping".into(),
            start_time_ms: 1_700_000_000_000,
            cgroup: String::new(),
            io_read_bps: Some(0),
            io_write_bps: Some(0),
            gpu: Vec::new(),
        };
        let mut refused = idle.clone();
        refused.pid = 10;
        refused.io_read_bps = None;
        refused.io_write_bps = None;
        let payload = Processes {
            process_count: 2,
            rows: vec![idle, refused],
            sampled_at_ms: 5,
        };
        let decoded =
            decode_processes(Frame::Binary(&payload.encode_to_vec())).expect("processes decode");
        assert_eq!(decoded.rows[0].io_read_bps, Some(0));
        assert_eq!(crate::view::io_rate(decoded.rows[0].io_read_bps), "0 B/s");
        assert_eq!(decoded.rows[1].io_read_bps, None);
        assert_eq!(
            crate::view::io_rate(decoded.rows[1].io_read_bps),
            "\u{2014}"
        );
    }

    #[test]
    fn kill_grammar_and_reply_decode() {
        assert_eq!(
            format_kill_request(4242, 1_700_000_002_500, KillSignal::Term),
            "kill:4242:1700000002500:TERM"
        );
        assert_eq!(format_kill_request(7, 0, KillSignal::Int), "kill:7:0:INT");
        let ok = decode_kill(Frame::Text(
            r#"{"ok":true,"pid":4242,"signal":"TERM","error":null}"#,
        ))
        .unwrap();
        assert!(ok.ok && ok.pid == 4242 && ok.signal == "TERM" && ok.error.is_none());
        // Large-error gzip variant decodes the same way.
        let err = decode_kill(Frame::Binary(&gz(
            br#"{"ok":false,"pid":1,"signal":"","error":"pid 1"}"#,
        )))
        .unwrap();
        assert!(!err.ok && err.error.as_deref() == Some("pid 1"));
        assert!(decode_kill(Frame::Text("nope")).is_err());
    }

    #[test]
    fn text_process_frame_is_an_error() {
        assert!(decode_processes(Frame::Text("{}")).is_err());
    }

    const DETAIL: &str = r#"{"process":{"pid":4242,"name":"hottest-proc","command":"hottest-proc --flag","cpu_usage":87.5,"mem_bytes":3221225472,"virtual_mem_bytes":4294967296,"shared_mem_bytes":null,"thread_count":3,"fd_count":null,"status":"Running","parent_pid":1,"user_id":1000,"group_id":1000,"start_time":1762500000,"cpu_time_user":123456,"cpu_time_system":654,"read_bytes":1024,"write_bytes":2048,"working_directory":"/tmp","executable_path":"/usr/bin/hottest-proc","child_processes":[],"threads":[{"tid":4242,"name":"hottest-proc","cpu_time_user":123456,"cpu_time_system":654,"status":"Running"}]},"cached_at":1762500000}"#;

    #[test]
    fn process_detail_text_and_gzip_decode_identically() {
        let a = decode_process_detail(Frame::Text(DETAIL))
            .unwrap()
            .expect("detail");
        let b = decode_process_detail(Frame::Binary(&gz(DETAIL.as_bytes())))
            .unwrap()
            .expect("detail gzip");
        assert_eq!(a, b);
        assert_eq!(a.process.pid, 4242);
        assert_eq!(a.process.name, "hottest-proc");
        assert!((a.process.cpu_usage - 87.5).abs() < 1e-6);
        assert_eq!(a.process.mem_bytes, 3 << 30);
        assert_eq!(a.process.status, "Running");
        assert_eq!(a.process.user_id, 1000);
        assert_eq!(a.process.thread_count, 3);
        assert_eq!(a.process.threads.len(), 1);
        assert_eq!(a.process.threads[0].tid, 4242);
        assert_eq!(a.cached_at, 1762500000);
        assert_eq!(
            encode_process_metrics_request(4242),
            "get_process_metrics:4242"
        );
    }

    #[test]
    fn process_detail_missing_pid_maps_to_none() {
        let err =
            r#"{"error":"Process 999999 not found","request":"get_process_metrics","pid":999999}"#;
        assert_eq!(decode_process_detail(Frame::Text(err)).unwrap(), None);
    }

    #[test]
    fn process_detail_unexpected_shape_is_an_error() {
        assert!(decode_process_detail(Frame::Text("{}")).is_err());
    }

    #[test]
    fn container_labels_decode_and_default() {
        let s = r#"{"labels":{"abc123":{"name":"web","image":"nginx","created":1790000000}},"cached_at":9}"#;
        let v = decode_container_labels(Frame::Text(s)).unwrap();
        assert_eq!(v.labels["abc123"].name, "web");
        assert_eq!(v.labels["abc123"].image, "nginx");
        assert_eq!(v.labels["abc123"].created, 1790000000);
        // An older agent or an empty reply yields no labels, not an error.
        let old = decode_container_labels(Frame::Text("{}")).unwrap();
        assert!(old.labels.is_empty());
        assert_eq!(old.cached_at, 0);
        // A label frame from the first agent build that shipped this call has
        // no `created` key; it must still decode, with 0.
        let legacy = r#"{"labels":{"abc123":{"name":"web","image":"nginx"}},"cached_at":9}"#;
        let l = decode_container_labels(Frame::Text(legacy)).unwrap();
        assert_eq!(l.labels["abc123"].name, "web");
        assert_eq!(l.labels["abc123"].created, 0);
    }

    #[test]
    fn process_detail_old_agent_payload_with_defaults() {
        // An older agent omits the optional scalars and children/threads.
        let s =
            r#"{"process":{"pid":7,"name":"x","cpu_usage":1.5,"mem_bytes":4096},"cached_at":99}"#;
        let d = decode_process_detail(Frame::Text(s))
            .unwrap()
            .expect("detail old");
        assert_eq!(d.process.pid, 7);
        assert_eq!(d.process.status, "");
        assert_eq!(d.process.user_id, 0);
        assert!(d.process.child_processes.is_empty());
        assert!(d.process.threads.is_empty());
        assert_eq!(d.cached_at, 99);
    }

    /// An old or hostile agent must not be able to put a secret-shaped value
    /// into the inspector even if it skipped agent-side redaction.
    #[test]
    fn process_detail_redacts_secrets_from_any_agent() {
        let s = r#"{"process":{"pid":7,"command":"app --password=hunter2 --port=8080","child_processes":[{"pid":8,"command":"child --token=abc"}]},"cached_at":1}"#;
        let d = decode_process_detail(Frame::Text(s))
            .unwrap()
            .expect("detail with secrets");
        assert_eq!(d.process.command, "app --password=[redacted] --port=8080");
        assert_eq!(
            d.process.child_processes[0].command,
            "child --token=[redacted]"
        );
    }

    // ---- Spike observations (#137) --------------------------------------

    const SPIKE_FULL: &str = r#"{
      "schema":"ebbtop.spike_observations/1",
      "agent_version":"0.5.4",
      "recording":"on",
      "boot_id":"boot-1",
      "bounds":{"max_span_ms":3600000,"max_bytes":16777216},
      "coverage":{"first_ts_ms":1000,"last_ts_ms":9000,"ticks":4,"gaps":[[2000,9000]]},
      "identities":[
        {"boot_id":"boot-1","pid":4000,"start_ticks":10901089,"comm":"reuseA",
         "workload":"host","first_ts_ms":1000,"last_ts_ms":4000,"samples":4,
         "peak_delta_ticks":100,"peak_elapsed_ms":1000,
         "rss_kb_first":10,"rss_kb_last":20},
        {"boot_id":"boot-1","pid":4000,"start_ticks":10901693,"comm":"reuseB",
         "workload":"host","first_ts_ms":6000,"last_ts_ms":9000,"samples":4,
         "peak_delta_ticks":400,"peak_elapsed_ms":1000,
         "rss_kb_first":30,"rss_kb_last":40}
      ],
      "records":[
        {"ts_ms":1000,"boot_id":"boot-1","pid":4000,"start_ticks":10901089,
         "comm":"reuseA","workload":"host","cpu_ticks":199,"rss_kb":10}
      ],
      "records_total":5000,
      "records_truncated":true,
      "records_unreadable":2
    }"#;

    #[test]
    fn spike_reply_decodes_the_whole_contract() {
        let SpikeReply::Data(d) = decode_spike_observations(Frame::Text(SPIKE_FULL)).unwrap()
        else {
            panic!("expected data");
        };
        assert_eq!(d.schema, SPIKE_OBSERVATIONS_SCHEMA);
        assert_eq!(d.agent_version, "0.5.4");
        assert!(d.recording_on());
        assert_eq!(d.boot_id, "boot-1");
        assert_eq!(d.bounds.max_span_ms, 3_600_000);
        assert_eq!(d.bounds.max_bytes, 16_777_216);
        assert_eq!(d.coverage.first_ts_ms, Some(1000));
        assert_eq!(d.coverage.last_ts_ms, Some(9000));
        assert_eq!(d.coverage.ticks, 4);
        assert_eq!(d.coverage.gaps, vec![[2000, 9000]]);
        assert_eq!(d.identities.len(), 2);
        // Two rows for one pid: the identity is (boot, pid, start_ticks).
        assert_eq!(d.identities[0].pid, d.identities[1].pid);
        assert_ne!(d.identities[0].start_ticks, d.identities[1].start_ticks);
        assert_eq!(d.identities[1].comm, "reuseB");
        assert_eq!(d.identities[1].peak_delta_ticks, Some(400));
        assert_eq!(d.records.len(), 1);
        assert_eq!(d.records_total, 5000);
        assert!(d.records_truncated);
        assert_eq!(d.records_unreadable, 2);
        // A gzipped reply decodes identically.
        let gz = gz(SPIKE_FULL.as_bytes());
        assert_eq!(
            decode_spike_observations(Frame::Binary(&gz)).unwrap(),
            decode_spike_observations(Frame::Text(SPIKE_FULL)).unwrap()
        );
    }

    /// Every field is defaulted, so an empty object is honest data (recording
    /// off, nothing retained), never a decode error.
    #[test]
    fn spike_reply_defaults_every_field() {
        let SpikeReply::Data(d) = decode_spike_observations(Frame::Text("{}")).unwrap() else {
            panic!("expected data");
        };
        assert_eq!(*d, SpikeObservations::default());
        assert!(!d.recording_on());
        let SpikeReply::Data(off) =
            decode_spike_observations(Frame::Text(r#"{"recording":"off"}"#)).unwrap()
        else {
            panic!("expected data");
        };
        assert!(!off.recording_on());
        assert!(off.identities.is_empty());
        assert_eq!(off.coverage.first_ts_ms, None);
    }

    /// The two agent error shapes stay apart, and a non-object or a
    /// wrong-typed field is a real decode error rather than an empty reply.
    #[test]
    fn spike_reply_separates_refusal_unavailable_and_malformed() {
        assert_eq!(
            decode_spike_observations(Frame::Text(
                r#"{"error":"read-only token scope","request":"observations"}"#
            ))
            .unwrap(),
            SpikeReply::Refused("read-only token scope".into())
        );
        assert_eq!(
            decode_spike_observations(Frame::Text(
                r#"{"error":"spike observations unavailable","request":"observations"}"#
            ))
            .unwrap(),
            SpikeReply::Unavailable("spike observations unavailable".into())
        );
        for bad in [
            "[]",
            "null",
            r#"{"schema":42}"#,
            r#"{"identities":"nope"}"#,
            "not json",
        ] {
            assert!(
                decode_spike_observations(Frame::Text(bad)).is_err(),
                "malformed reply must fail: {bad}"
            );
        }
    }

    #[test]
    fn spike_peak_is_derived_only_from_reported_ticks() {
        let id = SpikeIdentity {
            peak_delta_ticks: Some(603),
            peak_elapsed_ms: Some(1005),
            ..SpikeIdentity::default()
        };
        let p = id.peak_percent_one_core().unwrap();
        assert!((p - 600.0).abs() < 0.5, "6 cores is ~600% of one: {p}");
        // Fewer than two samples: the agent sends null, never a guessed rate.
        assert_eq!(SpikeIdentity::default().peak_percent_one_core(), None);
        let empty = SpikeIdentity {
            peak_delta_ticks: Some(1),
            peak_elapsed_ms: Some(0),
            ..SpikeIdentity::default()
        };
        assert_eq!(empty.peak_percent_one_core(), None);
    }
}
