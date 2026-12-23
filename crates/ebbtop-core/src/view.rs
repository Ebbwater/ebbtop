//! Renderer-neutral view helpers: formatting, process sort and filter.

use crate::wire::{Process, ProcessGpu};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SortKey {
    Pid,
    Name,
    User,
    State,
    Cpu,
    Mem,
    IoRead,
    IoWrite,
    /// The row's workload boundary, by its compact label (`workload_label`).
    Workload,
    /// Dominant-device SM utilization (`gpu_dominant`); rows with no GPU
    /// sample sort last, in both directions.
    Gpu,
    /// Summed per-device VRAM; rows with no VRAM sample sort last, in both
    /// directions.
    GpuVram,
}

/// The dominant GPU entry for a row: highest `sm_pct`, tie on highest
/// `vram_bytes`, then lowest `device_index`. A missing `sm_pct` ranks below
/// any reported value. Returns `None` for an empty slice.
pub fn gpu_dominant(gpus: &[ProcessGpu]) -> Option<&ProcessGpu> {
    gpus.iter().max_by(|a, b| {
        let sm_a = a.sm_pct.unwrap_or(-1.0);
        let sm_b = b.sm_pct.unwrap_or(-1.0);
        sm_a.total_cmp(&sm_b)
            .then_with(|| a.vram_bytes.unwrap_or(0).cmp(&b.vram_bytes.unwrap_or(0)))
            .then_with(|| b.device_index.cmp(&a.device_index))
    })
}

/// Dominant-device SM utilization, if any entry reports one.
pub fn gpu_sm_pct(gpus: &[ProcessGpu]) -> Option<f32> {
    gpu_dominant(gpus).and_then(|g| g.sm_pct)
}

/// Summed VRAM over all entries reporting one; `None` when no entry reports
/// VRAM (never a fabricated zero). Saturating, since wire values are
/// untrusted.
pub fn gpu_vram_bytes(gpus: &[ProcessGpu]) -> Option<u64> {
    let mut total: Option<u64> = None;
    for g in gpus {
        if let Some(v) = g.vram_bytes {
            total = Some(total.unwrap_or(0).saturating_add(v));
        }
    }
    total
}

/// GPU SM cell: dominant SM as a percent, or an em dash when no sample
/// reports one.
pub fn gpu_sm_cell(gpus: &[ProcessGpu]) -> String {
    match gpu_sm_pct(gpus) {
        Some(v) => format!("{v:.1}%"),
        None => "\u{2014}".to_string(),
    }
}

/// GPU VRAM cell: summed VRAM via `bytes`, or an em dash when no entry
/// reports one.
pub fn gpu_vram_cell(gpus: &[ProcessGpu]) -> String {
    match gpu_vram_bytes(gpus) {
        Some(v) => bytes(v),
        None => "\u{2014}".to_string(),
    }
}

/// Sort field for the workload roll-up table. `MemPct` and `Mem` are the same
/// key (`mem_bytes`), exactly as `SortKey::Mem` serves both memory columns of
/// the process table: a percentage of a fixed total orders the rows the same
/// way the byte count does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkloadSortKey {
    /// The label the row draws, case-insensitive.
    Name,
    Pids,
    Cpu,
    Mem,
    IoRead,
    IoWrite,
}

/// Whether a process row is root-owned. Phase 2 kill is disabled for these
/// (the agent only kills processes owned by its own uid).
pub fn is_root_owned(user: &str) -> bool {
    user == "root"
}

/// btop/ps one-letter state from a status string. Process states arrive as
/// sysinfo Display (`Runnable`, …); thread states arrive as /proc words
/// (`Running`, `Disk Sleep`, …).
pub fn state_letter(s: &str) -> &'static str {
    match s {
        "Runnable" | "Running" => "R",
        "Sleeping" => "S",
        "Idle" => "I",
        "UninterruptibleDiskSleep" | "Disk Sleep" => "D",
        "Stopped" => "T",
        "Tracing" | "Tracing Stop" => "t",
        "Zombie" => "Z",
        "Dead" => "X",
        "Wakekill" => "K",
        "Waking" => "W",
        "Parked" => "P",
        "LockBlocked" => "L",
        "" => "",
        _ => "?",
    }
}

/// Indexes into `rows`, filtered and sorted. Filter matches name, user or
/// pid as a case-insensitive substring. Ties break on pid so the order is
/// stable between ticks.
pub fn select_rows(rows: &[Process], filter: &str, key: SortKey, desc: bool) -> Vec<usize> {
    select_rows_by(rows, filter, key, desc, &workload_label)
}

/// `select_rows`, with `display` deciding the text a workload row shows.
///
/// The tables sort by the label the user reads, so a container that resolved to
/// a name sorts under that name instead of under `libpod-<id>`. The GUI passes
/// its own resolver (it is the only layer that knows the container labels);
/// `select_rows` is this function with the id-only label, which is what a host
/// with no container runtime gets anyway.
pub fn select_rows_by(
    rows: &[Process],
    filter: &str,
    key: SortKey,
    desc: bool,
    display: &dyn Fn(&str) -> String,
) -> Vec<usize> {
    let f = filter.trim().to_lowercase();
    let mut idx: Vec<usize> = (0..rows.len())
        .filter(|&i| {
            if f.is_empty() {
                return true;
            }
            let r = &rows[i];
            r.name.to_lowercase().contains(&f)
                || r.user.to_lowercase().contains(&f)
                || r.pid.to_string().contains(&f)
        })
        .collect();
    // Resolve each row's workload label once, not per comparison.
    let labels: Vec<String> = match key {
        SortKey::Workload => rows
            .iter()
            .map(|r| display(&workload_key(&r.cgroup)).to_lowercase())
            .collect(),
        _ => Vec::new(),
    };
    idx.sort_by(|&a, &b| {
        let (x, y) = (&rows[a], &rows[b]);
        // GPU keys: absent rows sort last in both directions (a present
        // row is never demoted by reversing the value order).
        match key {
            SortKey::Gpu => {
                let o = match (gpu_sm_pct(&x.gpu), gpu_sm_pct(&y.gpu)) {
                    (Some(vx), Some(vy)) => {
                        let o = vx.total_cmp(&vy);
                        if desc { o.reverse() } else { o }
                    }
                    (Some(_), None) => std::cmp::Ordering::Less,
                    (None, Some(_)) => std::cmp::Ordering::Greater,
                    (None, None) => std::cmp::Ordering::Equal,
                };
                return o.then(x.pid.cmp(&y.pid));
            }
            SortKey::GpuVram => {
                let o = match (gpu_vram_bytes(&x.gpu), gpu_vram_bytes(&y.gpu)) {
                    (Some(vx), Some(vy)) => {
                        let o = vx.cmp(&vy);
                        if desc { o.reverse() } else { o }
                    }
                    (Some(_), None) => std::cmp::Ordering::Less,
                    (None, Some(_)) => std::cmp::Ordering::Greater,
                    (None, None) => std::cmp::Ordering::Equal,
                };
                return o.then(x.pid.cmp(&y.pid));
            }
            _ => {}
        }
        let o = match key {
            SortKey::Pid => x.pid.cmp(&y.pid),
            SortKey::Name => x.name.to_lowercase().cmp(&y.name.to_lowercase()),
            SortKey::User => x.user.cmp(&y.user),
            SortKey::State => x.state.cmp(&y.state),
            SortKey::Cpu => x.cpu_usage.total_cmp(&y.cpu_usage),
            SortKey::Mem => x.mem_bytes.cmp(&y.mem_bytes),
            // Unavailable rates sort as zero: the cell shows an em dash,
            // the order stays deterministic.
            SortKey::IoRead => x.io_read_bps.unwrap_or(0).cmp(&y.io_read_bps.unwrap_or(0)),
            SortKey::IoWrite => x
                .io_write_bps
                .unwrap_or(0)
                .cmp(&y.io_write_bps.unwrap_or(0)),
            SortKey::Workload => labels[a].cmp(&labels[b]),
            // Handled above, before this match.
            SortKey::Gpu | SortKey::GpuVram => std::cmp::Ordering::Equal,
        };
        let o = if desc { o.reverse() } else { o };
        o.then(x.pid.cmp(&y.pid))
    });
    idx
}

/// IEC bytes: "512 B", "1.5 KiB", "12.3 GiB".
pub fn bytes(n: u64) -> String {
    const U: [&str; 6] = ["B", "KiB", "MiB", "GiB", "TiB", "PiB"];
    let mut v = n as f64;
    let mut i = 0;
    while v >= 1024.0 && i < U.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    if i == 0 {
        format!("{n} B")
    } else if v >= 100.0 {
        format!("{v:.0} {}", U[i])
    } else {
        format!("{v:.1} {}", U[i])
    }
}

/// A block-layer I/O rate for a table cell: `Some` formats via `bytes`
/// plus "/s"; `None` (unavailable) is an em dash, never a false zero.
pub fn io_rate(bps: Option<u64>) -> String {
    match bps {
        Some(v) => format!("{}/s", bytes(v)),
        None => "\u{2014}".to_string(),
    }
}

/// Bytes per second as bits per second, btop style: "1.2 Mbps".
pub fn rate_bits(bps: f64) -> String {
    let b = bps * 8.0;
    let (v, u) = if b >= 1e9 {
        (b / 1e9, "Gbps")
    } else if b >= 1e6 {
        (b / 1e6, "Mbps")
    } else if b >= 1e3 {
        (b / 1e3, "Kbps")
    } else {
        (b, "bps")
    };
    if u == "bps" {
        format!("{v:.0} {u}")
    } else {
        format!("{v:.1} {u}")
    }
}

/// Millisecond age as "0.3s" / "12s" / "4m".
pub fn age(ms: i64) -> String {
    let ms = ms.max(0);
    if ms < 10_000 {
        format!("{:.1}s", ms as f64 / 1000.0)
    } else if ms < 120_000 {
        format!("{}s", ms / 1000)
    } else {
        format!("{}m", ms / 60_000)
    }
}

/// Uptime as "5d 5h", "3h 12m" or "7m".
pub fn uptime(s: u64) -> String {
    let (d, h, m) = (s / 86_400, s % 86_400 / 3_600, s % 3_600 / 60);
    if d > 0 {
        format!("{d}d {h}h")
    } else if h > 0 {
        format!("{h}h {m}m")
    } else {
        format!("{m}m")
    }
}

/// CPU microseconds as "1.5s", "1m 30s" or "1h 2m".
pub fn cpu_time(us: u64) -> String {
    if us < 60_000_000 {
        format!("{:.1}s", us as f64 / 1_000_000.0)
    } else {
        let s = us / 1_000_000;
        if s < 3600 {
            format!("{}m {}s", s / 60, s % 60)
        } else {
            format!("{}h {}m", s / 3600, s % 3600 / 60)
        }
    }
}

/// The boundary that owns a process, derived from its cgroup path. Engine
/// agnostic on purpose: podman, docker, nspawn, a plain systemd service and a
/// login session all resolve through the same three rules.
///
/// 1. A systemd unit (`*.service`) that is not the login session manager
///    (`user@1000.service`). On a quadlet host this is the container's own
///    unit and it groups the payload together with its conmon/pasta helpers.
/// 2. A container id (`libpod-<id>`, `libpod-payload-<id>`,
///    `libpod-conmon-<id>.scope`). Rootless containers under the user session
///    manager have no unit of their own, so the id is the boundary.
/// 3. The nearest transient scope (`*.scope`).
///
/// Anything else, and any legacy agent that reports no cgroup, returns an
/// empty key, meaning "the host".
pub fn workload_key(cgroup: &str) -> String {
    let segs: Vec<&str> = cgroup.split('/').filter(|s| !s.is_empty()).collect();
    if let Some(s) = segs
        .iter()
        .rev()
        .find(|s| s.ends_with(".service") && !s.starts_with("user@"))
    {
        return (*s).to_string();
    }
    if let Some(id) = segs.iter().rev().find_map(|s| container_id(s)) {
        return format!("libpod-{id}");
    }
    if let Some(s) = segs.iter().rev().find(|s| s.ends_with(".scope")) {
        return (*s).to_string();
    }
    String::new()
}

/// Container id embedded in one cgroup segment, if the segment is a podman
/// scope. Accepts `libpod-<id>`, `libpod-payload-<id>` and
/// `libpod-conmon-<id>.scope`, with or without the `.scope` suffix. Requires
/// at least 12 hex characters so a name that merely starts with `libpod-`
/// does not match.
pub fn container_id(segment: &str) -> Option<&str> {
    let rest = segment.strip_prefix("libpod-")?;
    let rest = rest.strip_prefix("payload-").unwrap_or(rest);
    let rest = rest.strip_prefix("conmon-").unwrap_or(rest);
    let rest = rest.strip_suffix(".scope").unwrap_or(rest);
    (rest.len() >= 12 && rest.bytes().all(|b| b.is_ascii_hexdigit())).then_some(rest)
}

/// Compact label for a workload key in a table cell: "(host)" for the empty
/// key, a container id shortened to its 12-character form, or a unit name
/// without the ".service" suffix.
pub fn workload_label(key: &str) -> String {
    if key.is_empty() {
        return "(host)".to_string();
    }
    if let Some(id) = key.strip_prefix("libpod-") {
        let n = id.len().min(12);
        // get(..n), not &id[..n]: a byte index can land inside a multi-byte
        // UTF-8 char. Unreachable through values workload_key produces
        // (container ids are ASCII hex), but this fn is public and takes
        // any string, so slice defensively instead of panicking.
        return format!("libpod-{}", id.get(..n).unwrap_or(id));
    }
    key.strip_suffix(".service").unwrap_or(key).to_string()
}

/// `YYYY-MM-DD` for a unix timestamp, in UTC, without a date crate: one hover
/// string does not justify a dependency. `None` for 0, which is what an absent
/// timestamp and an older agent both decode to. The result is a canonical
/// timestamp, not prose, so it is never localized.
pub fn created_date(created: u64) -> Option<String> {
    if created == 0 {
        return None;
    }
    // Civil date from days since the epoch (Howard Hinnant's `civil_from_days`,
    // the algorithm `time` and `chrono` use internally).
    let days = (created / 86_400) as i64;
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097; // [0, 146096]
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365; // [0, 399]
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100); // [0, 365]
    let mp = (5 * doy + 2) / 153; // [0, 11]
    let d = doy - (153 * mp + 2) / 5 + 1; // [1, 31]
    let m = if mp < 10 { mp + 3 } else { mp - 9 }; // [1, 12]
    let y = if m <= 2 { y + 1 } else { y };
    Some(format!("{y:04}-{m:02}-{d:02}"))
}

/// One workload roll-up: a container, a systemd unit, or the host.
#[derive(Debug, Clone, PartialEq)]
pub struct WorkloadGroup {
    /// `workload_key` for the group; empty string is the host itself.
    pub key: String,
    pub pids: usize,
    pub cpu_usage: f32,
    pub mem_bytes: u64,
    /// Summed block-layer rates over rows that reported them; `None`
    /// when no row in the group has a rate (never shown as zero).
    pub io_read_bps: Option<u64>,
    pub io_write_bps: Option<u64>,
}

/// Aggregate the process list by `workload_key`, biggest memory first, then
/// by key so the order is stable between ticks.
///
/// These sums are only as complete as the rows the agent could see. A group
/// whose helper processes live outside the boundary under-reports, so treat
/// the total as "what this boundary's visible processes use", not as a
/// billing-grade container total.
pub fn group_by_workload(rows: &[Process]) -> Vec<WorkloadGroup> {
    let mut out: Vec<WorkloadGroup> = Vec::new();
    let mut index: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    for r in rows {
        let key = workload_key(&r.cgroup);
        match index.get(&key) {
            Some(&i) => {
                let g = &mut out[i];
                g.pids += 1;
                g.cpu_usage += r.cpu_usage;
                // Wire values are untrusted: near-u64::MAX counters must not
                // panic a debug build or wrap a release one.
                g.mem_bytes = g.mem_bytes.saturating_add(r.mem_bytes);
                if let Some(v) = r.io_read_bps {
                    g.io_read_bps = Some(g.io_read_bps.unwrap_or(0).saturating_add(v));
                }
                if let Some(v) = r.io_write_bps {
                    g.io_write_bps = Some(g.io_write_bps.unwrap_or(0).saturating_add(v));
                }
            }
            None => {
                index.insert(key.clone(), out.len());
                out.push(WorkloadGroup {
                    key,
                    pids: 1,
                    cpu_usage: r.cpu_usage,
                    mem_bytes: r.mem_bytes,
                    io_read_bps: r.io_read_bps,
                    io_write_bps: r.io_write_bps,
                });
            }
        }
    }
    out.sort_by(|a, b| {
        b.mem_bytes
            .cmp(&a.mem_bytes)
            .then_with(|| a.key.cmp(&b.key))
    });
    out
}

/// Sort a workload roll-up in place by the column the user clicked.
///
/// `group_by_workload` already returns the default order (memory descending,
/// key ascending) and keeps doing so for its callers; this is the GUI's
/// draw-time re-order on top of that. Ties break on `key` so two groups with
/// the same CPU or memory keep a stable order between ticks.
pub fn sort_workloads(groups: &mut [WorkloadGroup], key: WorkloadSortKey, desc: bool) {
    sort_workloads_by(groups, key, desc, &workload_label)
}

/// `sort_workloads`, with `display` deciding the text the Name column shows
/// and sorts by. A container the agent resolved keeps its container name in the
/// cell, so ordering by `libpod-<id>` would disagree with what the user reads.
pub fn sort_workloads_by(
    groups: &mut [WorkloadGroup],
    key: WorkloadSortKey,
    desc: bool,
    display: &dyn Fn(&str) -> String,
) {
    // Carry the shown label with its group so it is resolved once per group
    // rather than once per comparison, and cannot fall out of step with the
    // rows it describes.
    let mut keyed: Vec<(String, WorkloadGroup)> = groups
        .iter()
        .map(|g| {
            let shown = match key {
                WorkloadSortKey::Name => display(&g.key).to_lowercase(),
                _ => String::new(),
            };
            (shown, g.clone())
        })
        .collect();
    keyed.sort_by(|(la, a), (lb, b)| {
        let o = match key {
            WorkloadSortKey::Name => la.cmp(lb),
            WorkloadSortKey::Pids => a.pids.cmp(&b.pids),
            WorkloadSortKey::Cpu => a.cpu_usage.total_cmp(&b.cpu_usage),
            WorkloadSortKey::Mem => a.mem_bytes.cmp(&b.mem_bytes),
            WorkloadSortKey::IoRead => a.io_read_bps.unwrap_or(0).cmp(&b.io_read_bps.unwrap_or(0)),
            WorkloadSortKey::IoWrite => a
                .io_write_bps
                .unwrap_or(0)
                .cmp(&b.io_write_bps.unwrap_or(0)),
        };
        let o = if desc { o.reverse() } else { o };
        o.then_with(|| a.key.cmp(&b.key))
    });
    for (slot, (_, g)) in groups.iter_mut().zip(keyed) {
        *slot = g;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(pid: u32, name: &str, user: &str, cpu: f32, mem: u64) -> Process {
        Process {
            pid,
            name: name.into(),
            cpu_usage: cpu,
            mem_bytes: mem,
            user: user.into(),
            state: "Sleeping".into(),
            start_time_ms: 0,
            cgroup: String::new(),
            io_read_bps: None,
            io_write_bps: None,
            gpu: Vec::new(),
        }
    }

    fn pgpu(device_index: u32, sm: Option<f32>, vram: Option<u64>) -> ProcessGpu {
        ProcessGpu {
            device_index,
            sm_pct: sm,
            mem_pct: None,
            vram_bytes: vram,
        }
    }

    #[test]
    fn gpu_dominant_picks_highest_sm_then_vram_then_lowest_index() {
        assert_eq!(gpu_dominant(&[]), None);
        let gs = vec![
            pgpu(1, Some(10.0), Some(100)),
            pgpu(0, Some(10.0), Some(200)),
            pgpu(2, Some(10.0), Some(200)),
            pgpu(0, None, Some(999)),
        ];
        // Highest sm is a tie at 10.0; highest vram (200) wins over 100;
        // between the two 200s, the lowest index (0) wins.
        let d = gpu_dominant(&gs).unwrap();
        assert_eq!(d.device_index, 0);
        assert_eq!(d.vram_bytes, Some(200));
        // A reported 0.0 beats a missing sm.
        let gs2 = vec![pgpu(0, None, None), pgpu(1, Some(0.0), None)];
        assert_eq!(gpu_dominant(&gs2).unwrap().device_index, 1);
    }

    #[test]
    fn gpu_cells_render_dash_for_empty() {
        assert_eq!(gpu_sm_cell(&[]), "\u{2014}");
        assert_eq!(gpu_vram_cell(&[]), "\u{2014}");
        let gs = vec![pgpu(0, Some(42.5), Some(1536))];
        assert_eq!(gpu_sm_cell(&gs), "42.5%");
        assert_eq!(gpu_vram_cell(&gs), "1.5 KiB");
        // Summed across devices.
        let gs2 = vec![pgpu(0, None, Some(1024)), pgpu(1, Some(1.0), Some(1024))];
        assert_eq!(gpu_vram_bytes(&gs2), Some(2048));
        assert_eq!(gpu_sm_pct(&gs2), Some(1.0));
    }

    #[test]
    fn sort_gpu_and_vram_absent_last_both_directions() {
        let mut rows = vec![
            p(1, "a", "svc-user", 0.0, 0),
            p(2, "b", "svc-user", 0.0, 0),
            p(3, "c", "svc-user", 0.0, 0),
        ];
        rows[0].gpu = vec![pgpu(0, Some(5.0), Some(10))];
        rows[2].gpu = vec![pgpu(0, Some(50.0), Some(20))];
        // Row 1 has no GPU at all: last in both directions.
        assert_eq!(
            select_rows(&rows, "", SortKey::Gpu, false)
                .iter()
                .map(|&i| rows[i].pid)
                .collect::<Vec<_>>(),
            vec![1, 3, 2]
        );
        assert_eq!(
            select_rows(&rows, "", SortKey::Gpu, true)
                .iter()
                .map(|&i| rows[i].pid)
                .collect::<Vec<_>>(),
            vec![3, 1, 2]
        );
        assert_eq!(
            select_rows(&rows, "", SortKey::GpuVram, false)
                .iter()
                .map(|&i| rows[i].pid)
                .collect::<Vec<_>>(),
            vec![1, 3, 2]
        );
        assert_eq!(
            select_rows(&rows, "", SortKey::GpuVram, true)
                .iter()
                .map(|&i| rows[i].pid)
                .collect::<Vec<_>>(),
            vec![3, 1, 2]
        );
    }

    #[test]
    fn sort_cpu_desc_with_pid_tiebreak() {
        let rows = vec![
            p(3, "a", "root", 1.0, 0),
            p(1, "b", "svc-user", 5.0, 0),
            p(2, "c", "svc-user", 1.0, 0),
        ];
        let pids: Vec<u32> = select_rows(&rows, "", SortKey::Cpu, true)
            .iter()
            .map(|&i| rows[i].pid)
            .collect();
        assert_eq!(pids, vec![1, 2, 3]);
    }

    #[test]
    fn filter_matches_name_user_pid_case_insensitive() {
        let rows = vec![
            p(10, "Gateway", "svc-user", 0.0, 0),
            p(222, "sshd", "root", 0.0, 0),
        ];
        assert_eq!(select_rows(&rows, "gate", SortKey::Pid, false), vec![0]);
        assert_eq!(select_rows(&rows, "ROOT", SortKey::Pid, false), vec![1]);
        assert_eq!(select_rows(&rows, "22", SortKey::Pid, false), vec![1]);
        assert_eq!(select_rows(&rows, "  ", SortKey::Pid, false), vec![0, 1]);
    }

    #[test]
    fn root_owned() {
        assert!(is_root_owned("root"));
        assert!(!is_root_owned("svc-user"));
        assert!(!is_root_owned(""));
    }

    #[test]
    fn cpu_time_formatting() {
        assert_eq!(cpu_time(1_500_000), "1.5s");
        assert_eq!(cpu_time(90_000_000), "1m 30s");
        assert_eq!(cpu_time(3_726_000_000), "1h 2m");
        assert_eq!(cpu_time(0), "0.0s");
    }

    #[test]
    fn state_letter_covers_thread_words() {
        assert_eq!(state_letter("Running"), "R");
        assert_eq!(state_letter("Disk Sleep"), "D");
        assert_eq!(state_letter("Tracing Stop"), "t");
        assert_eq!(state_letter("Unknown"), "?");
    }

    #[test]
    fn formatting() {
        assert_eq!(bytes(512), "512 B");
        assert_eq!(bytes(1536), "1.5 KiB");
        assert_eq!(bytes(32_729_354_240), "30.5 GiB");
        assert_eq!(rate_bits(125_000.0), "1.0 Mbps");
        assert_eq!(rate_bits(10.0), "80 bps");
        assert_eq!(age(300), "0.3s");
        assert_eq!(age(45_000), "45s");
        assert_eq!(age(600_000), "10m");
        assert_eq!(state_letter("UninterruptibleDiskSleep"), "D");
        assert_eq!(state_letter("Mystery"), "?");
        assert_eq!(uptime(453_201), "5d 5h");
        assert_eq!(uptime(11_520), "3h 12m");
        assert_eq!(uptime(420), "7m");
    }

    /// Real cgroup path shapes (podman 5.7.0, rootless, quadlet units); the
    /// container id is a fixture, not a live one.
    const ID: &str = "65326a2caf20c491810c381f5b09e81c74c0fef5819e05ddd4205ec0335d25d7";

    fn pg(cgroup: &str, mem: u64, cpu: f32) -> Process {
        Process {
            cgroup: cgroup.into(),
            ..p(1, "x", "svc-user", cpu, mem)
        }
    }

    #[test]
    fn workload_key_groups_payload_with_its_helpers() {
        let payload = format!(
            "/user.slice/user-1000.slice/user@1000.service/app.slice/atlas-db.service/libpod-payload-{ID}"
        );
        let conmon =
            "/user.slice/user-1000.slice/user@1000.service/app.slice/atlas-db.service/runtime";
        assert_eq!(workload_key(&payload), "atlas-db.service");
        assert_eq!(workload_key(conmon), "atlas-db.service");
    }

    /// Wire values are untrusted: near-u64::MAX RSS rows must saturate the
    /// per-workload sum instead of panicking (debug) or wrapping (release).
    #[test]
    fn workload_mem_sum_saturates_instead_of_overflowing() {
        let rows = vec![
            pg("web.service", u64::MAX, 1.0),
            pg("web.service", 100, 1.0),
        ];
        let groups = group_by_workload(&rows);
        assert_eq!(groups[0].mem_bytes, u64::MAX);
    }

    /// `workload_label` is public and takes any string; a multi-byte
    /// character at the 12-byte cut must slice defensively, not panic.
    #[test]
    fn workload_label_slices_on_char_boundaries() {
        let key = format!(
            "libpod-{}",
            "ab\u{e9}".repeat(8) /* 24 bytes, cut lands mid-char */
        );
        let label = workload_label(&key);
        assert!(label.starts_with("libpod-"), "{label}");
    }

    #[test]
    fn created_date_renders_utc_civil_dates() {
        assert_eq!(
            created_date(0),
            None,
            "0 means the agent did not report one"
        );
        assert_eq!(created_date(1_700_000_000).as_deref(), Some("2023-11-14"));
        assert_eq!(created_date(1_790_535_986).as_deref(), Some("2026-09-27"));
        // A leap day, and the second day of the epoch.
        assert_eq!(created_date(1_709_164_800).as_deref(), Some("2024-02-29"));
        assert_eq!(created_date(86_400).as_deref(), Some("1970-01-02"));
    }

    #[test]
    fn workload_key_falls_back_to_container_id_without_a_unit() {
        let payload = format!(
            "/user.slice/user-1000.slice/user@1000.service/user.slice/libpod-{ID}.scope/container"
        );
        let conmon = format!(
            "/user.slice/user-1000.slice/user@1000.service/user.slice/libpod-conmon-{ID}.scope"
        );
        assert_eq!(workload_key(&payload), format!("libpod-{ID}"));
        assert_eq!(workload_key(&conmon), format!("libpod-{ID}"));
    }

    #[test]
    fn workload_key_units_scopes_and_host() {
        assert_eq!(
            workload_key(
                "/user.slice/user-1000.slice/user@1000.service/app.slice/ci-runner.service"
            ),
            "ci-runner.service"
        );
        assert_eq!(workload_key("/init.scope"), "init.scope");
        assert_eq!(workload_key(""), "");
        assert_eq!(workload_key("/"), "");
    }

    #[test]
    fn container_id_only_matches_real_ids() {
        assert_eq!(container_id(&format!("libpod-payload-{ID}")), Some(ID));
        assert_eq!(container_id(&format!("libpod-conmon-{ID}.scope")), Some(ID));
        assert_eq!(container_id(&format!("libpod-{ID}.scope")), Some(ID));
        assert_eq!(container_id("libpod-notanid"), None);
        assert_eq!(container_id("atlas-db.service"), None);
    }

    #[test]
    fn workload_labels_are_short_but_identifying() {
        assert_eq!(workload_label(""), "(host)");
        assert_eq!(workload_label("atlas-db.service"), "atlas-db");
        assert_eq!(workload_label("init.scope"), "init.scope");
        assert_eq!(
            workload_label(&format!("libpod-{ID}")),
            "libpod-65326a2caf20"
        );
    }

    #[test]
    fn group_by_workload_sums_and_orders() {
        let payload = format!(
            "/user.slice/user-1000.slice/user@1000.service/app.slice/atlas-db.service/libpod-payload-{ID}"
        );
        let conmon =
            "/user.slice/user-1000.slice/user@1000.service/app.slice/atlas-db.service/runtime";
        let ci = "/user.slice/user-1000.slice/user@1000.service/app.slice/ci-runner.service";
        let rows = vec![
            pg(&payload, 900 << 20, 4.0),
            pg(conmon, 3 << 20, 0.5),
            pg(ci, 100 << 20, 1.0),
            pg("", 1 << 20, 0.0),
        ];
        let groups = group_by_workload(&rows);
        assert_eq!(groups.len(), 3);
        assert_eq!(groups[0].key, "atlas-db.service");
        assert_eq!(groups[0].pids, 2);
        assert_eq!(groups[0].mem_bytes, 903 << 20);
        assert_eq!(groups[0].cpu_usage, 4.5);
        assert_eq!(groups[1].key, "ci-runner.service");
        assert_eq!(groups[2].key, "");
    }

    /// Four groups with distinct PIDs and CPU%, one memory tie (atlas-db and
    /// ci-runner) and one CPU tie (atlas-db and the host group, whose label is
    /// "(host)"), so every direction is unambiguous and the tiebreak is
    /// exercised on both numeric keys.
    fn sort_fixture() -> Vec<WorkloadGroup> {
        vec![
            WorkloadGroup {
                key: "atlas-db.service".into(),
                pids: 3,
                cpu_usage: 4.5,
                mem_bytes: 900 << 20,
                io_read_bps: Some(10 << 20),
                io_write_bps: Some(40 << 20),
            },
            WorkloadGroup {
                key: "atlas-search.service".into(),
                pids: 2,
                cpu_usage: 6.0,
                mem_bytes: 700 << 20,
                io_read_bps: Some(30 << 20),
                io_write_bps: Some(50 << 20),
            },
            WorkloadGroup {
                key: "ci-runner.service".into(),
                pids: 5,
                cpu_usage: 1.0,
                mem_bytes: 900 << 20,
                io_read_bps: Some(20 << 20),
                io_write_bps: Some(15 << 20),
            },
            WorkloadGroup {
                key: String::new(),
                pids: 7,
                cpu_usage: 4.5,
                mem_bytes: 100 << 20,
                io_read_bps: None,
                io_write_bps: None,
            },
        ]
    }

    fn keys_after(key: WorkloadSortKey, desc: bool) -> Vec<String> {
        let mut g = sort_fixture();
        sort_workloads(&mut g, key, desc);
        g.iter().map(|w| w.key.clone()).collect()
    }

    /// Every key, both directions. Text starts A-Z and numbers start
    /// high-first in the GUI, but the helper honours `desc` literally.
    #[test]
    fn sort_workloads_covers_every_key_in_both_directions() {
        assert_eq!(
            keys_after(WorkloadSortKey::Name, false),
            [
                "",
                "atlas-db.service",
                "atlas-search.service",
                "ci-runner.service"
            ]
        );
        assert_eq!(
            keys_after(WorkloadSortKey::Name, true),
            [
                "ci-runner.service",
                "atlas-search.service",
                "atlas-db.service",
                ""
            ]
        );
        assert_eq!(
            keys_after(WorkloadSortKey::Pids, false),
            [
                "atlas-search.service",
                "atlas-db.service",
                "ci-runner.service",
                ""
            ]
        );
        assert_eq!(
            keys_after(WorkloadSortKey::Pids, true),
            [
                "",
                "ci-runner.service",
                "atlas-db.service",
                "atlas-search.service"
            ]
        );
        // Equal CPU: the tiebreak is the key, ascending in both directions,
        // so a reversed sort does not shuffle equal rows between ticks.
        assert_eq!(
            keys_after(WorkloadSortKey::Cpu, true),
            [
                "atlas-search.service",
                "",
                "atlas-db.service",
                "ci-runner.service"
            ]
        );
        assert_eq!(
            keys_after(WorkloadSortKey::Cpu, false),
            [
                "ci-runner.service",
                "",
                "atlas-db.service",
                "atlas-search.service"
            ]
        );
        // Equal memory, same rule.
        assert_eq!(
            keys_after(WorkloadSortKey::Mem, true),
            [
                "atlas-db.service",
                "ci-runner.service",
                "atlas-search.service",
                ""
            ]
        );
        assert_eq!(
            keys_after(WorkloadSortKey::Mem, false),
            [
                "",
                "atlas-search.service",
                "atlas-db.service",
                "ci-runner.service"
            ]
        );
        // IO rates sort like other numbers; the host group has no rate
        // (None sorts as zero, below every reported rate).
        assert_eq!(
            keys_after(WorkloadSortKey::IoRead, true),
            [
                "atlas-search.service",
                "ci-runner.service",
                "atlas-db.service",
                ""
            ]
        );
        assert_eq!(
            keys_after(WorkloadSortKey::IoRead, false),
            [
                "",
                "atlas-db.service",
                "ci-runner.service",
                "atlas-search.service"
            ]
        );
        // Write order differs from read order, so swapping the two
        // comparators fails here.
        assert_eq!(
            keys_after(WorkloadSortKey::IoWrite, true),
            [
                "atlas-search.service",
                "atlas-db.service",
                "ci-runner.service",
                ""
            ]
        );
        assert_eq!(
            keys_after(WorkloadSortKey::IoWrite, false),
            [
                "",
                "ci-runner.service",
                "atlas-db.service",
                "atlas-search.service"
            ]
        );
    }

    #[test]
    fn sort_processes_by_io_rate_treats_unavailable_as_zero() {
        let mut rows = vec![
            p(1, "a", "svc-user", 0.0, 0),
            p(2, "b", "svc-user", 0.0, 0),
            p(3, "c", "svc-user", 0.0, 0),
        ];
        rows[0].io_read_bps = None;
        rows[1].io_read_bps = Some(5);
        rows[2].io_read_bps = Some(9);
        let pids: Vec<u32> = select_rows(&rows, "", SortKey::IoRead, true)
            .iter()
            .map(|&i| rows[i].pid)
            .collect();
        assert_eq!(pids, [3, 2, 1]);
    }

    #[test]
    fn group_by_workload_sums_io_rates_when_present() {
        let mut a = p(1, "a", "svc-user", 0.0, 0);
        a.cgroup = "/system.slice/svc.service".into();
        a.io_read_bps = Some(3);
        a.io_write_bps = Some(4);
        let mut b = p(2, "b", "svc-user", 0.0, 0);
        b.cgroup = "/system.slice/svc.service".into();
        b.io_read_bps = Some(4);
        let c = p(3, "c", "svc-user", 0.0, 0);
        let groups = group_by_workload(&[a, b, c]);
        let svc = groups.iter().find(|g| g.key == "svc.service").unwrap();
        assert_eq!(svc.io_read_bps, Some(7));
        // b is in the group but reported no write rate: the roll-up sums the
        // available rows only (4, from a), never counts the gap as zero.
        assert_eq!(svc.io_write_bps, Some(4));
        let host = groups.iter().find(|g| g.key.is_empty()).unwrap();
        assert_eq!(host.io_read_bps, None);
        assert_eq!(io_rate(host.io_read_bps), "\u{2014}");
    }

    /// A readable counter that did not move renders as "0 B/s" — a claim the
    /// process did no block-layer I/O. An unreadable counter renders as an em
    /// dash, which is a different claim ("the kernel would not say"). Issue
    /// #106 acceptance: permission gaps never render as zero.
    #[test]
    fn zero_rate_and_unavailable_rate_render_differently() {
        assert_eq!(io_rate(Some(0)), "0 B/s");
        assert_eq!(io_rate(None), "\u{2014}");
    }

    /// Name ordering is case-insensitive, like the process table's Name
    /// column: "Alpha" and "alpha" sort together, not by ASCII case.
    #[test]
    fn sort_workloads_name_ignores_case() {
        let mut g = vec![
            WorkloadGroup {
                key: "zulu.service".into(),
                pids: 1,
                cpu_usage: 0.0,
                mem_bytes: 0,
                io_read_bps: None,
                io_write_bps: None,
            },
            WorkloadGroup {
                key: "".into(),
                pids: 1,
                cpu_usage: 0.0,
                mem_bytes: 0,
                io_read_bps: None,
                io_write_bps: None,
            },
            WorkloadGroup {
                key: "Alpha.service".into(),
                pids: 1,
                cpu_usage: 0.0,
                mem_bytes: 0,
                io_read_bps: None,
                io_write_bps: None,
            },
        ];
        sort_workloads(&mut g, WorkloadSortKey::Name, false);
        let labels: Vec<String> = g.iter().map(|w| workload_label(&w.key)).collect();
        assert_eq!(labels, ["(host)", "Alpha", "zulu"]);
    }

    /// The default order (`Mem`, descending) is byte-identical to what
    /// `group_by_workload` returns, so a fresh launch looks exactly like the
    /// memory-ordered pane today.
    #[test]
    fn default_workload_sort_matches_group_by_workload() {
        let payload = format!(
            "/user.slice/user-1000.slice/user@1000.service/app.slice/atlas-db.service/libpod-payload-{ID}"
        );
        let conmon =
            "/user.slice/user-1000.slice/user@1000.service/app.slice/atlas-db.service/runtime";
        let rows = vec![
            pg(&payload, 900 << 20, 4.0),
            pg(conmon, 3 << 20, 0.5),
            pg("/init.scope", 1 << 20, 0.0),
            pg("/user.slice/app.slice/b-2.service", 900 << 20, 1.0),
            pg("/user.slice/app.slice/a-1.service", 900 << 20, 2.0),
        ];
        let expected = group_by_workload(&rows);
        let mut sorted = expected.clone();
        sort_workloads(&mut sorted, WorkloadSortKey::Mem, true);
        assert_eq!(sorted, expected);
        // The memory tie on two groups broke on key, and the summed atlas-db
        // group outranks both of them.
        assert_eq!(
            expected.iter().map(|w| w.key.as_str()).collect::<Vec<_>>(),
            [
                "atlas-db.service",
                "a-1.service",
                "b-2.service",
                "init.scope"
            ]
        );
    }

    /// `SortKey::Workload` orders the process table by the same label the
    /// cell draws, A-Z by default, with today's pid tiebreak.
    #[test]
    fn select_rows_sorts_by_workload_label_then_pid() {
        let base = "/user.slice/user-1000.slice/user@1000.service/app.slice";
        let mut rows = vec![
            p(9, "a", "svc-user", 0.0, 0),
            p(4, "b", "svc-user", 0.0, 0),
            p(7, "c", "svc-user", 0.0, 0),
            p(2, "d", "svc-user", 0.0, 0),
        ];
        rows[1].cgroup = format!("{base}/zulu.service");
        rows[2].cgroup = format!("{base}/alpha.service");
        // Rows 0 and 3 are the host group (empty key): same label, so pid
        // decides between them.
        let pids = |desc| -> Vec<u32> {
            select_rows(&rows, "", SortKey::Workload, desc)
                .iter()
                .map(|&i| rows[i].pid)
                .collect()
        };
        assert_eq!(pids(false), vec![2, 9, 7, 4]);
    }

    /// `select_rows_by`/`sort_workloads_by` order by the DISPLAYED label, so a
    /// container the GUI resolved to a name sorts under that name rather than
    /// under its `libpod-<id>` key. This is the property the merge with the
    /// sortable workloads pane depends on: without it the pane would sort
    /// "zulu" above "web" depending on ids, and the user would read a list
    /// that looks unsorted.
    #[test]
    fn display_resolver_decides_the_workload_order() {
        let base = "/user.slice/user-1000.slice/user@1000.service/app.slice";
        let za = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        let zb = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
        // `zulu` has the SMALLER id, `web` the larger one: id order and name
        // order disagree, which is what makes the assertion meaningful.
        let display = |key: &str| -> String {
            match key.strip_prefix("libpod-") {
                Some(id) if id == za => "zulu".to_string(),
                Some(id) if id == zb => "web".to_string(),
                _ => workload_label(key),
            }
        };
        let mut groups = vec![
            WorkloadGroup {
                key: format!("libpod-{zb}"),
                pids: 1,
                cpu_usage: 0.0,
                mem_bytes: 0,
                io_read_bps: None,
                io_write_bps: None,
            },
            WorkloadGroup {
                key: format!("libpod-{za}"),
                pids: 1,
                cpu_usage: 0.0,
                mem_bytes: 0,
                io_read_bps: None,
                io_write_bps: None,
            },
        ];
        sort_workloads_by(&mut groups, WorkloadSortKey::Name, false, &display);
        assert_eq!(
            groups.iter().map(|g| display(&g.key)).collect::<Vec<_>>(),
            ["web", "zulu"],
            "name order must follow the drawn label, not the id"
        );
        // The key-only helper still orders by the id label, which is what a
        // host with no container runtime draws anyway.
        sort_workloads(&mut groups, WorkloadSortKey::Name, false);
        assert_eq!(
            groups.iter().map(|g| g.key.as_str()).collect::<Vec<_>>(),
            [format!("libpod-{za}"), format!("libpod-{zb}")]
        );

        let mut rows = vec![
            p(1, "a", "svc-user", 0.0, 0),
            p(2, "b", "svc-user", 0.0, 0),
            p(3, "c", "svc-user", 0.0, 0),
        ];
        rows[0].cgroup = format!("{base}/libpod-{zb}.scope");
        rows[1].cgroup = format!("{base}/libpod-{za}.scope");
        let pids = |desc| -> Vec<u32> {
            select_rows_by(&rows, "", SortKey::Workload, desc, &display)
                .iter()
                .map(|&i| rows[i].pid)
                .collect()
        };
        // `(host)` sorts first: `(` precedes any letter, and that is the
        // label the pane draws for the empty key.
        assert_eq!(pids(false), vec![3, 1, 2]);
        assert_eq!(pids(true), vec![2, 1, 3]);
    }
}
