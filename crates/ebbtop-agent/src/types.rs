//! Data types sent to the client over WebSocket.
//! Keep this module minimal and stable — it defines the wire format.

use crate::gpu::{GpuMetrics, ProcessGpu};
use serde::Serialize;

#[derive(Debug, Clone, Serialize)]
pub struct DiskInfo {
    pub name: String,
    pub total: u64,
    pub available: u64,
    pub temperature: Option<f32>,
    pub is_partition: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct NetworkInfo {
    pub name: String,
    pub received: u64,
    pub transmitted: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct ProcessInfo {
    pub pid: u32,
    pub name: String,
    pub cpu_usage: f32,
    pub mem_bytes: u64,
    /// ebbtop: owner name (uid string if not in /etc/passwd).
    pub user: String,
    /// ebbtop: process state from sysinfo (Display form).
    pub state: String,
    /// ebbtop: agent epoch ms when the process started (0 = unknown).
    pub start_time_ms: u64,
    /// ebbtop: cgroup path (unified v2 "0::" path, or the v1 systemd path).
    /// Empty when unreadable or on a platform without cgroups.
    pub cgroup: String,
    /// ebbtop: block-layer read bytes/sec over the agent's last IO
    /// window (5s cadence, Linux only). None = unavailable.
    pub io_read_bps: Option<u64>,
    /// ebbtop: block-layer write bytes/sec, same window as above.
    pub io_write_bps: Option<u64>,
    /// ebbtop: per-device GPU samples (proto field 11; NVIDIA/Linux only,
    /// empty otherwise). One entry per device reporting this pid.
    pub gpu: Vec<ProcessGpu>,
}

/// ebbtop: cumulative bytes since boot for one whole disk.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct DiskIo {
    pub name: String,
    pub read_bytes: u64,
    pub written_bytes: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct Metrics {
    /// Epoch ms when this snapshot was actually collected. The agent serves
    /// TTL-cached snapshots, so the client needs the AGENT's sample time to
    /// compute rates — measuring against client receive time turned cache
    /// hits into a 0-then-2x sawtooth in the network graphs.
    pub sampled_at_ms: u64,
    pub cpu_total: f32,
    pub cpu_per_core: Vec<f32>,
    pub mem_total: u64,
    pub mem_used: u64,
    pub swap_total: u64,
    pub swap_used: u64,
    pub hostname: String,
    pub cpu_temp_c: Option<f32>,
    pub disks: Vec<DiskInfo>,
    pub networks: Vec<NetworkInfo>,
    pub top_processes: Vec<ProcessInfo>,
    pub gpus: Option<Vec<GpuMetrics>>,
    /// ebbtop: 1, 5, 15 minute load average.
    pub load_avg: Option<[f64; 3]>,
    /// ebbtop: seconds since boot.
    pub uptime_s: Option<u64>,
    /// ebbtop: per-disk cumulative I/O counters.
    pub disk_io: Vec<DiskIo>,
    /// ebbtop: CPU model from `/proc/cpuinfo` `model name`. None when the
    /// file/field is missing, the value is empty, or this is not Linux —
    /// never a placeholder, so a client can tell "unknown" from a real name.
    pub cpu_model: Option<String>,
    /// ebbtop P3a: agent build version (the same value the discovery
    /// responder returns and `--version` prints).
    pub agent_version: String,
    /// ebbtop P3a: random per-boot nonce, minted once per agent process. A
    /// client that sees it change knows the agent restarted.
    pub boot_nonce: String,
    /// ebbtop 0.5.1: host architecture (`std::env::consts::ARCH`, e.g.
    /// `x86_64`, `aarch64`). Additive and optional: an agent older than
    /// 0.5.1 sends no field, so a client decodes `None` and falls back to the
    /// platform string.
    pub arch: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ProcessesPayload {
    pub process_count: usize,
    pub top_processes: Vec<ProcessInfo>,
    /// ebbtop: epoch ms when this payload was collected (cache hits keep it).
    pub sampled_at_ms: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct ThreadInfo {
    pub tid: u32,             // Thread ID
    pub name: String,         // Thread name (from /proc/{pid}/task/{tid}/comm)
    pub cpu_time_user: u64,   // User CPU time in microseconds
    pub cpu_time_system: u64, // System CPU time in microseconds
    pub status: String,       // Thread status (Running, Sleeping, etc.)
}

#[derive(Debug, Clone, Serialize)]
pub struct DetailedProcessInfo {
    pub pid: u32,
    pub name: String,
    pub command: String,
    pub cpu_usage: f32,
    pub mem_bytes: u64,
    pub virtual_mem_bytes: u64,
    pub shared_mem_bytes: Option<u64>,
    pub thread_count: u32,
    pub fd_count: Option<u32>,
    pub status: String,
    pub parent_pid: Option<u32>,
    pub user_id: u32,
    pub group_id: u32,
    pub start_time: u64,      // Unix timestamp
    pub cpu_time_user: u64,   // Microseconds
    pub cpu_time_system: u64, // Microseconds
    pub read_bytes: Option<u64>,
    pub write_bytes: Option<u64>,
    pub working_directory: Option<String>,
    pub executable_path: Option<String>,
    pub child_processes: Vec<DetailedProcessInfo>,
    pub threads: Vec<ThreadInfo>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ProcessMetricsResponse {
    pub process: DetailedProcessInfo,
    pub cached_at: u64, // Unix timestamp when this data was cached
}

#[derive(Debug, Clone, Serialize)]
pub struct JournalEntry {
    pub timestamp: String, // RFC 3339 UTC, for display
    pub timestamp_us: u64, // epoch microseconds, for sorting/formatting
    pub priority: LogLevel,
    pub message: String,
    pub unit: Option<String>, // systemd unit name
    pub pid: Option<u32>,
    pub comm: Option<String>, // process command name
    pub uid: Option<u32>,
    pub gid: Option<u32>,
}

#[derive(Debug, Clone, Serialize)]
pub enum LogLevel {
    Emergency = 0,
    Alert = 1,
    Critical = 2,
    Error = 3,
    Warning = 4,
    Notice = 5,
    Info = 6,
    Debug = 7,
}

#[derive(Debug, Clone, Serialize)]
pub struct JournalResponse {
    pub entries: Vec<JournalEntry>,
    pub total_count: u32,
    pub truncated: bool,
    /// journalctl's own explanation when the result is empty because of
    /// journal ACCESS (not absence of logs) — e.g. a user-run agent asking
    /// about a system service. None when entries exist or nothing to say.
    pub notice: Option<String>,
    pub cached_at: u64, // Unix timestamp when this data was cached
}

/// ebbtop: reply to a `kill:<pid>:<start_time_ms>:<TERM|INT>` request.
/// `error` is a short stable reason; it never contains the auth token.
#[derive(Debug, Clone, serde::Serialize)]
pub struct KillOutcome {
    pub ok: bool,
    pub pid: u32,
    pub signal: String,
    pub error: Option<String>,
}
