// gpu.rs

#[cfg(any(all(feature = "gpu", target_os = "linux"), test))]
use std::collections::HashSet;
#[cfg(any(all(feature = "gpu", target_os = "linux"), test))]
use std::path::{Path, PathBuf};
#[cfg(any(all(feature = "gpu", target_os = "linux"), test))]
use std::time::Duration;

#[derive(Debug, Clone, serde::Serialize)]
pub struct GpuMetrics {
    /// ebbtop WS2: NVML device index (0-based). Additive field; gfxinfo
    /// reports the first device only, so it always sends 0.
    pub index: u32,
    pub name: String,
    pub utilization_gpu_pct: u32, // 0..100
    pub mem_used_bytes: u64,
    pub mem_total_bytes: u64,
    /// ebbtop: edge temperature in °C. Additive field; older clients
    /// ignore it and an agent that cannot read it sends `null`.
    pub temperature_c: Option<f32>,
}

/// One device's per-process GPU sample (proto `ProcessGpu`, field 11).
/// `sm_pct`/`mem_pct` are the mean of the NVML samples returned since the
/// last query for this pid on this device (0..100); `vram_bytes` is the
/// `usedGpuMemory` for the pid on this device, absent when null.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct ProcessGpu {
    pub device_index: u32,
    pub sm_pct: Option<f32>,
    pub mem_pct: Option<f32>,
    pub vram_bytes: Option<u64>,
}

/// One NVML process-utilization sample, decoupled from the nvml-wrapper
/// type so `merge_gpu_procs` is testable without hardware.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GpuUtilSample {
    pub pid: u32,
    pub sm_util: u32,
    pub mem_util: u32,
}

/// One running-process VRAM entry (compute or graphics list), with the
/// `Unavailable` sentinel already collapsed to `None`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GpuVramEntry {
    pub pid: u32,
    pub vram_bytes: Option<u64>,
}

/// Merge utilization samples and VRAM lists for one device into per-pid
/// `ProcessGpu` entries, sorted by pid.
///
/// - `sm_pct`/`mem_pct` are the mean of `sm_util`/`mem_util` across all
///   samples returned since the last query for that pid, clamped 0..100
///   (the driver returns at most the latest sample per query, so this
///   is usually the latest sample; the mean is kept as specified).
/// - VRAM is deduped by pid across `compute` and `graphics`: a non-null
///   value wins over a null one, and values are never summed across rows.
/// - A pid with only a sample, only VRAM, or both yields one entry;
///   a pid whose only VRAM entry is null and which has no sample yields
///   no entry (nothing to report).
pub fn merge_gpu_procs(
    device_index: u32,
    samples: &[GpuUtilSample],
    compute: &[GpuVramEntry],
    graphics: &[GpuVramEntry],
) -> Vec<(u32, ProcessGpu)> {
    use std::collections::BTreeMap;
    #[derive(Default)]
    struct Agg {
        sm_sum: u64,
        mem_sum: u64,
        count: usize,
        vram: Option<u64>,
    }
    let mut by_pid: BTreeMap<u32, Agg> = BTreeMap::new();
    for s in samples {
        let agg = by_pid.entry(s.pid).or_default();
        agg.sm_sum += u64::from(s.sm_util);
        agg.mem_sum += u64::from(s.mem_util);
        agg.count += 1;
    }
    for entry in compute.iter().chain(graphics.iter()) {
        let agg = by_pid.entry(entry.pid).or_default();
        if agg.vram.is_none() {
            agg.vram = entry.vram_bytes;
        }
    }
    by_pid
        .into_iter()
        .filter_map(|(pid, agg)| {
            let has_sample = agg.count > 0;
            if !has_sample && agg.vram.is_none() {
                return None;
            }
            Some((
                pid,
                ProcessGpu {
                    device_index,
                    sm_pct: has_sample
                        .then(|| (agg.sm_sum as f32 / agg.count as f32).clamp(0.0, 100.0)),
                    mem_pct: has_sample
                        .then(|| (agg.mem_sum as f32 / agg.count as f32).clamp(0.0, 100.0)),
                    vram_bytes: agg.vram,
                },
            ))
        })
        .collect()
}

/// What a probe concluded, in allowlisted terms only (journal-safe):
/// fixed source names, a library basename, the kernel module version,
/// and a fixed error-kind string. Never a full path, never raw
/// dlopen/NVML error text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProbeInfo {
    /// `soname` | `pin` | `discovered` | `default` | `gfx` | `none`.
    pub source: &'static str,
    pub lib_basename: String,
    pub kernel_version: Option<String>,
    /// `version-mismatch` | `driver-not-loaded` | `library-not-found` |
    /// `function-not-found` | `no-permission` | `unknown` | `None`.
    pub err_kind: Option<&'static str>,
}

/// Cap on auto-discovered candidate init attempts per probe.
#[cfg(any(all(feature = "gpu", target_os = "linux"), test))]
const MAX_DISCOVERED_CANDIDATES: usize = 8;

/// System roots scanned for versioned `libnvidia-ml.so.*` files (Linux).
/// Immediate subdirectories (Debian triplets such as
/// `x86_64-linux-gnu`) and their `nvidia/` children are scanned too;
/// see `discover_candidates`.
#[cfg(all(target_os = "linux", any(feature = "gpu", test)))]
const SEARCH_ROOTS: &[&str] = &[
    "/usr/lib",
    "/usr/lib64",
    "/usr/local/lib",
    "/usr/local/lib64",
    "/lib",
    "/lib64",
    "/usr/lib/nvidia",
    "/usr/local/cuda/lib64",
];

#[cfg(any(all(feature = "gpu", target_os = "linux"), test))]
fn search_roots() -> Vec<PathBuf> {
    #[cfg(target_os = "linux")]
    {
        SEARCH_ROOTS.iter().map(PathBuf::from).collect()
    }
    #[cfg(not(target_os = "linux"))]
    {
        Vec::new()
    }
}

/// Parse a dotted-numeric version (`580.196.07`, or `1` for the soname).
#[cfg(any(all(feature = "gpu", target_os = "linux"), test))]
fn parse_dotted_version(s: &str) -> Option<Vec<u64>> {
    if s.is_empty() {
        return None;
    }
    s.split('.')
        .map(|part| {
            if part.is_empty() || !part.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            part.parse().ok()
        })
        .collect()
}

/// The version in a `libnvidia-ml.so.<version>` file name, if the name
/// has one. The unversioned `libnvidia-ml.so` and non-numeric suffixes
/// are rejected.
#[cfg(any(all(feature = "gpu", target_os = "linux"), test))]
fn parse_lib_version(file_name: &str) -> Option<Vec<u64>> {
    parse_dotted_version(file_name.strip_prefix("libnvidia-ml.so.")?)
}

#[cfg(any(all(feature = "gpu", target_os = "linux"), test))]
fn is_stub_path(path: &Path) -> bool {
    path.components().any(|c| c.as_os_str() == "stubs")
}

#[cfg(any(all(feature = "gpu", target_os = "linux"), test))]
fn scan_dir(dir: &Path, out: &mut Vec<(PathBuf, Vec<u64>)>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        let Some(version) = parse_lib_version(name) else {
            continue;
        };
        let path = entry.path();
        if is_stub_path(&path) || !path.is_file() {
            continue;
        }
        out.push((path, version));
    }
}

/// Enumerate versioned NVML libraries under `roots` (and their immediate
/// subdirectories, plus each subdirectory's `nvidia/` child), best first:
/// an exact match for `kernel_version`, then newest version first, then
/// path order. Canonical duplicates collapse; at most
/// `MAX_DISCOVERED_CANDIDATES` survive. Trial `init()` is the real
/// version check, so ordering only saves attempts.
#[cfg(any(all(feature = "gpu", target_os = "linux"), test))]
pub(crate) fn discover_candidates(roots: &[PathBuf], kernel_version: Option<&str>) -> Vec<PathBuf> {
    let mut found: Vec<(PathBuf, Vec<u64>)> = Vec::new();
    for root in roots {
        scan_dir(root, &mut found);
        let Ok(entries) = std::fs::read_dir(root) else {
            continue;
        };
        for entry in entries.flatten() {
            let sub = entry.path();
            if sub.is_dir() {
                scan_dir(&sub, &mut found);
                scan_dir(&sub.join("nvidia"), &mut found);
            }
        }
    }
    found.sort_by(|a, b| a.0.cmp(&b.0));
    let mut seen: HashSet<PathBuf> = HashSet::new();
    let mut deduped: Vec<(PathBuf, Vec<u64>)> = Vec::new();
    for (path, version) in found {
        let key = std::fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
        if seen.insert(key) {
            deduped.push((path, version));
        }
    }
    let kernel_parsed = kernel_version.and_then(parse_dotted_version);
    deduped.sort_by(|a, b| {
        let exact = |path: &Path, version: &[u64]| {
            let name = path.file_name().map(|n| n.to_string_lossy());
            (kernel_version.is_some()
                && name
                    .as_ref()
                    .is_some_and(|n| *n == format!("libnvidia-ml.so.{}", kernel_version.unwrap())))
                || (kernel_parsed.is_some() && kernel_parsed.as_deref() == Some(version))
        };
        let (ea, eb) = (exact(&a.0, &a.1), exact(&b.0, &b.1));
        eb.cmp(&ea)
            .then_with(|| b.1.cmp(&a.1))
            .then_with(|| a.0.cmp(&b.0))
    });
    deduped.truncate(MAX_DISCOVERED_CANDIDATES);
    deduped.into_iter().map(|(path, _)| path).collect()
}

/// First token of `/sys/module/nvidia/version` content, if it is a plain
/// version string. Anything else is treated as absent.
#[cfg(any(all(feature = "gpu", target_os = "linux"), test))]
fn parse_kernel_version(s: &str) -> Option<String> {
    let tok = s.split_whitespace().next()?;
    let plain = !tok.is_empty()
        && tok
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '_' || c == '-');
    plain.then(|| tok.to_string())
}

/// The loaded NVIDIA kernel module's version (Linux only).
#[cfg(any(all(feature = "gpu", target_os = "linux"), test))]
pub(crate) fn kernel_module_version() -> Option<String> {
    #[cfg(target_os = "linux")]
    {
        std::fs::read_to_string("/sys/module/nvidia/version")
            .ok()
            .and_then(|s| parse_kernel_version(&s))
    }
    #[cfg(not(target_os = "linux"))]
    {
        None
    }
}

/// Re-probe backoff after `failures` consecutive failed probes:
/// 60s, 120s, 240s, then capped at 300s.
#[cfg(any(all(feature = "gpu", target_os = "linux"), test))]
pub(crate) fn probe_backoff(failures: u32) -> Duration {
    let shift = failures.saturating_sub(1).min(4);
    Duration::from_secs((60u64.checked_shl(shift).unwrap_or(u64::MAX)).min(300))
}

/// The one journal line for a probe conclusion. Basename-only library
/// name (a pin path may contain a home directory) and allowlisted
/// result kinds; `next_retry_s` is shown on failure only.
#[cfg(any(all(feature = "gpu", target_os = "linux"), test))]
pub(crate) fn journal_probe_line(
    info: &ProbeInfo,
    ok: bool,
    attempts: u32,
    next_retry_s: u32,
) -> String {
    let kernel = info.kernel_version.as_deref().unwrap_or("unknown");
    let lib = info
        .lib_basename
        .rsplit('/')
        .next()
        .filter(|s| !s.is_empty())
        .unwrap_or("none");
    if ok {
        format!(
            "ebbtop gpu probe source={} lib={} kernel={} result=ok attempts={}",
            info.source, lib, kernel, attempts
        )
    } else {
        format!(
            "ebbtop gpu probe source={} lib={} kernel={} result={} attempts={} next_retry_s={}",
            info.source,
            lib,
            kernel,
            info.err_kind.unwrap_or("no-gpu"),
            attempts,
            next_retry_s
        )
    }
}

/// Collect metrics for the active GPU. `None` when there is no usable GPU.
///
/// Linux only in this release: the NVML/gfxinfo probes read sysfs and
/// `libnvidia-ml.so` paths, and neither macOS nor Windows has a verified
/// collector. The `gpu` cargo feature is therefore an inert no-op on the
/// Windows build (see `docs/platform-windows.md` and `Cargo.toml`): asking
/// for it on a non-Linux target compiles no GPU code and collects nothing.
///
/// Runs on a dedicated worker thread (see `worker`): gfxinfo's handle holds
/// an `Rc<Nvml>` (not `Send`), and *creating* it runs a full NVML library
/// init — ~20ms of blocking work that used to execute on the async runtime
/// for every collection. The worker owns one handle for the process lifetime,
/// so steady-state collection is just NVML queries. Measured on an RTX 5080
/// box, re-initing per collect was ~80% of the agent's entire active CPU.
#[cfg(all(feature = "gpu", target_os = "linux"))]
pub async fn collect_all_gpus() -> Option<Vec<GpuMetrics>> {
    worker::collect().await
}

#[cfg(not(all(feature = "gpu", target_os = "linux")))]
pub async fn collect_all_gpus() -> Option<Vec<GpuMetrics>> {
    None
}

/// Per-process GPU samples keyed by pid (proto field 11), on the same
/// NVML worker handle as `collect_all_gpus`. Empty when there is no
/// NVIDIA device, on the `--no-default-features` / non-Linux build, or
/// when the driver has no new sample yet (`NotFound` is no-new-data).
#[cfg(all(feature = "gpu", target_os = "linux"))]
pub async fn collect_gpu_procs() -> std::collections::HashMap<u32, Vec<ProcessGpu>> {
    worker::collect_procs().await
}

#[cfg(not(all(feature = "gpu", target_os = "linux")))]
pub async fn collect_gpu_procs() -> std::collections::HashMap<u32, Vec<ProcessGpu>> {
    std::collections::HashMap::new()
}

#[cfg(all(feature = "gpu", target_os = "linux"))]
mod worker {
    use super::{
        GpuMetrics, ProbeInfo, discover_candidates, journal_probe_line, kernel_module_version,
        probe_backoff, search_roots,
    };
    use once_cell::sync::OnceCell;
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    enum Request {
        Devices(tokio::sync::oneshot::Sender<Option<Vec<GpuMetrics>>>),
        Procs(tokio::sync::oneshot::Sender<std::collections::HashMap<u32, Vec<super::ProcessGpu>>>),
    }

    static TX: OnceCell<mpsc::Sender<Request>> = OnceCell::new();

    pub async fn collect() -> Option<Vec<GpuMetrics>> {
        let tx = TX.get_or_init(spawn);
        let (reply_tx, reply_rx) = tokio::sync::oneshot::channel();
        tx.send(Request::Devices(reply_tx)).ok()?;
        reply_rx.await.ok().flatten()
    }

    pub async fn collect_procs() -> std::collections::HashMap<u32, Vec<super::ProcessGpu>> {
        let tx = TX.get_or_init(spawn);
        let (reply_tx, reply_rx) = tokio::sync::oneshot::channel();
        if tx.send(Request::Procs(reply_tx)).is_err() {
            return std::collections::HashMap::new();
        }
        reply_rx.await.unwrap_or_default()
    }

    fn spawn() -> mpsc::Sender<Request> {
        let (tx, rx) = mpsc::channel::<Request>();
        std::thread::Builder::new()
            .name("ebbtop-gpu".into())
            .spawn(move || run(rx))
            .expect("spawn gpu worker thread");
        tx
    }

    enum Handle {
        /// gfxinfo's own detection (AMD sysfs, NVIDIA via unversioned NVML).
        /// Fallback only, after every direct NVML attempt.
        Gfx(Box<dyn gfxinfo::Gpu>),
        /// Direct NVML loaded from an explicit library path. All devices
        /// are enumerated on each collect (WS2).
        Nvml(Box<nvml_wrapper::Nvml>),
    }

    fn make_info(
        source: &'static str,
        lib_basename: String,
        kernel_version: &Option<String>,
        err_kind: Option<&'static str>,
    ) -> ProbeInfo {
        ProbeInfo {
            source,
            lib_basename,
            kernel_version: kernel_version.clone(),
            err_kind,
        }
    }

    fn basename_of(path: &str) -> String {
        std::path::Path::new(path)
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "none".to_string())
    }

    /// Allowlisted journal kind for an NVML init failure. Raw error text
    /// (dlopen messages can embed paths) never reaches ProbeInfo.
    fn err_kind(e: &nvml_wrapper::error::NvmlError) -> &'static str {
        use nvml_wrapper::error::NvmlError::*;
        match e {
            LibRmVersionMismatch => "version-mismatch",
            DriverNotLoaded => "driver-not-loaded",
            LibraryNotFound | LibloadingError(_) => "library-not-found",
            FailedToLoadSymbol(_) => "function-not-found",
            NoPermission => "no-permission",
            _ => "unknown",
        }
    }

    fn err_rank(kind: &str) -> u32 {
        match kind {
            "version-mismatch" => 5,
            "driver-not-loaded" => 4,
            "library-not-found" | "function-not-found" => 3,
            "no-permission" => 2,
            _ => 1,
        }
    }

    fn note_err(best: &mut Option<&'static str>, e: &nvml_wrapper::error::NvmlError) {
        let kind = err_kind(e);
        if best.is_none_or(|b| err_rank(kind) > err_rank(b)) {
            *best = Some(kind);
        }
    }

    fn try_init(
        path: &std::ffi::OsStr,
    ) -> Result<nvml_wrapper::Nvml, nvml_wrapper::error::NvmlError> {
        nvml_wrapper::Nvml::builder().lib_path(path).init()
    }

    /// Probe order (WS1 reconciliation): direct NVML first —
    /// `libnvidia-ml.so.1` soname, then the operator pin, then
    /// auto-discovered versioned libraries, then the default
    /// `Nvml::init()` path — and gfxinfo only as a fallback.
    /// `init()` runs `nvmlInit_v2`, which rejects a library whose
    /// version differs from the loaded kernel module, so the first
    /// success is a version match by construction.
    fn probe_impl() -> (Option<Handle>, ProbeInfo, u32) {
        let kernel_version = kernel_module_version();
        let mut attempts = 0u32;
        let mut best_err: Option<&'static str> = None;

        // 1. Normal soname (loader resolves Debian multiarch etc.).
        attempts += 1;
        match try_init(std::ffi::OsStr::new("libnvidia-ml.so.1")) {
            Ok(nvml) => {
                return (
                    Some(Handle::Nvml(Box::new(nvml))),
                    make_info(
                        "soname",
                        "libnvidia-ml.so.1".to_string(),
                        &kernel_version,
                        None,
                    ),
                    attempts,
                );
            }
            Err(e) => note_err(&mut best_err, &e),
        }

        // 2. Explicit pin. Covers a host whose loaded kernel module
        // matches an older userspace library kept outside the searched
        // roots (a driver upgrade waiting for a reboot): the system
        // path fails the version check, the pinned one does not.
        if let Ok(pin) = std::env::var("EBBTOP_AGENT_NVML_LIB")
            .or_else(|_| std::env::var("SOCKTOP_AGENT_NVML_LIB"))
            && !pin.is_empty()
        {
            attempts += 1;
            match try_init(std::ffi::OsStr::new(&pin)) {
                Ok(nvml) => {
                    return (
                        Some(Handle::Nvml(Box::new(nvml))),
                        make_info("pin", basename_of(&pin), &kernel_version, None),
                        attempts,
                    );
                }
                Err(e) => note_err(&mut best_err, &e),
            }
        }

        // 3. Auto-discovered versioned libraries on disk.
        for cand in discover_candidates(&search_roots(), kernel_version.as_deref()) {
            attempts += 1;
            let basename = cand
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| "none".to_string());
            match try_init(cand.as_os_str()) {
                Ok(nvml) => {
                    return (
                        Some(Handle::Nvml(Box::new(nvml))),
                        make_info("discovered", basename, &kernel_version, None),
                        attempts,
                    );
                }
                Err(e) => note_err(&mut best_err, &e),
            }
        }

        // 4. nvml-wrapper default path (`libnvidia-ml.so` on Linux).
        attempts += 1;
        match nvml_wrapper::Nvml::init() {
            Ok(nvml) => {
                return (
                    Some(Handle::Nvml(Box::new(nvml))),
                    make_info(
                        "default",
                        "libnvidia-ml.so".to_string(),
                        &kernel_version,
                        None,
                    ),
                    attempts,
                );
            }
            Err(e) => note_err(&mut best_err, &e),
        }

        // 5. gfxinfo fallback (its own AMD/NVIDIA detection).
        attempts += 1;
        match gfxinfo::active_gpu() {
            Ok(g) => (
                Some(Handle::Gfx(g)),
                make_info("gfx", "gfxinfo".to_string(), &kernel_version, None),
                attempts,
            ),
            Err(_) => (
                None,
                make_info("none", "none".to_string(), &kernel_version, best_err),
                attempts,
            ),
        }
    }

    // The 2-tuple form of `probe_impl` (attempt count only matters to
    // the journal line in `run`).
    #[allow(dead_code)]
    fn probe() -> (Option<Handle>, ProbeInfo) {
        let (handle, info, _attempts) = probe_impl();
        (handle, info)
    }

    fn collect_from(handle: &Handle) -> Option<Vec<GpuMetrics>> {
        match handle {
            Handle::Gfx(gpu) => {
                let info = gpu.info();
                // gfxinfo reports millidegrees; 0 means "not available".
                let temp = info.temperature();
                Some(vec![GpuMetrics {
                    index: 0,
                    name: gpu.model().to_string(),
                    utilization_gpu_pct: info.load_pct().clamp(0, 100),
                    mem_used_bytes: info.used_vram(),
                    mem_total_bytes: info.total_vram(),
                    temperature_c: (temp > 0).then(|| temp as f32 / 1000.0),
                }])
            }
            Handle::Nvml(nvml) => {
                use nvml_wrapper::enum_wrappers::device::TemperatureSensor;
                // WS2: every device, not just index 0. A device that
                // fails to query is skipped, not fatal to the others.
                let count = nvml.device_count().ok()?;
                let mut out = Vec::with_capacity(count as usize);
                for index in 0..count {
                    let Ok(device) = nvml.device_by_index(index) else {
                        continue;
                    };
                    let Ok(mem) = device.memory_info() else {
                        continue;
                    };
                    out.push(GpuMetrics {
                        index,
                        name: device.name().unwrap_or_else(|_| "NVIDIA GPU".into()),
                        utilization_gpu_pct: device
                            .utilization_rates()
                            .map(|u| u.gpu.clamp(0, 100))
                            .unwrap_or(0),
                        mem_used_bytes: mem.used,
                        mem_total_bytes: mem.total,
                        temperature_c: device
                            .temperature(TemperatureSensor::Gpu)
                            .ok()
                            .map(|t| t as f32),
                    });
                }
                Some(out)
            }
        }
    }

    /// Per-process GPU samples for the NVML handle. `last_seen` is
    /// per-device and mutated only on a successful non-empty query:
    /// `NotFound` (and any other error) means "no new sample yet", so
    /// `last_seen` is left unchanged and never reset or latched.
    /// gfxinfo handles have no per-process data.
    fn collect_procs_from(
        handle: &Handle,
        last_seen: &mut std::collections::HashMap<u32, Option<u64>>,
    ) -> std::collections::HashMap<u32, Vec<super::ProcessGpu>> {
        use super::{GpuUtilSample, GpuVramEntry, merge_gpu_procs};
        use nvml_wrapper::enums::device::UsedGpuMemory;
        let Handle::Nvml(nvml) = handle else {
            return std::collections::HashMap::new();
        };
        let Ok(count) = nvml.device_count() else {
            return std::collections::HashMap::new();
        };
        let mut out: std::collections::HashMap<u32, Vec<super::ProcessGpu>> =
            std::collections::HashMap::new();
        for index in 0..count {
            let Ok(device) = nvml.device_by_index(index) else {
                continue;
            };
            let seen = last_seen.get(&index).copied().flatten();
            let mut samples: Vec<GpuUtilSample> = Vec::new();
            match device.process_utilization_stats(seen) {
                Ok(v) if !v.is_empty() => {
                    let latest = v.iter().map(|s| s.timestamp).max();
                    if let Some(ts) = latest {
                        last_seen.insert(index, Some(ts));
                    }
                    samples = v
                        .into_iter()
                        .map(|s| GpuUtilSample {
                            pid: s.pid,
                            sm_util: s.sm_util,
                            mem_util: s.mem_util,
                        })
                        .collect();
                }
                // NotFound (and any other error): no new data; keep
                // `last_seen` unchanged.
                _ => {}
            }
            let to_entries = |rows: Vec<nvml_wrapper::struct_wrappers::device::ProcessInfo>| {
                rows.into_iter()
                    .map(|r| GpuVramEntry {
                        pid: r.pid,
                        vram_bytes: match r.used_gpu_memory {
                            UsedGpuMemory::Used(v) => Some(v),
                            UsedGpuMemory::Unavailable => None,
                        },
                    })
                    .collect::<Vec<_>>()
            };
            let compute = device
                .running_compute_processes()
                .ok()
                .map(to_entries)
                .unwrap_or_default();
            let graphics = device
                .running_graphics_processes()
                .ok()
                .map(to_entries)
                .unwrap_or_default();
            for (pid, gpu) in merge_gpu_procs(index, &samples, &compute, &graphics) {
                out.entry(pid).or_default().push(gpu);
            }
        }
        out
    }

    fn run(rx: mpsc::Receiver<Request>) {
        let mut handle: Option<Handle> = None;
        // Negative cache with backoff: a failed probe is retried after
        // probe_backoff(failures), so a driver loaded (or a matching
        // library installed) after agent start is picked up without a
        // restart, while GPU-less hosts stop paying init attempts.
        let mut failures: u32 = 0;
        let mut next_probe_at = Instant::now();
        let mut journaled_failure = false;
        let mut journaled_success = false;
        let mut last_seen: std::collections::HashMap<u32, Option<u64>> =
            std::collections::HashMap::new();
        // Procs cache: driver samples are ~1 s apart, so a fresh result
        // is served for 1 s instead of re-querying NVML on every poll.
        let mut cached_procs: Option<(
            Instant,
            std::collections::HashMap<u32, Vec<super::ProcessGpu>>,
        )> = None;
        while let Ok(request) = rx.recv() {
            if handle.is_none() && Instant::now() >= next_probe_at {
                let (probed, info, attempts) = probe_impl();
                if probed.is_some() {
                    failures = 0;
                    next_probe_at = Instant::now();
                    if !journaled_success {
                        crate::kill::journal_line(&journal_probe_line(&info, true, attempts, 0));
                        journaled_success = true;
                    }
                } else {
                    failures = failures.saturating_add(1);
                    let retry = probe_backoff(failures);
                    next_probe_at = Instant::now() + retry;
                    if !journaled_failure && !journaled_success {
                        crate::kill::journal_line(&journal_probe_line(
                            &info,
                            false,
                            attempts,
                            retry.as_secs() as u32,
                        ));
                        journaled_failure = true;
                    }
                }
                handle = probed;
                if handle.is_none() {
                    // No NVIDIA device: no NVML calls, and no stale cache.
                    cached_procs = None;
                }
            }
            match request {
                Request::Devices(reply) => {
                    let out = handle.as_ref().and_then(collect_from);
                    // Drop a dead handle so the next due probe re-inits: a live
                    // GPU cannot report 0 total VRAM (session died, e.g. driver
                    // reload), and a None collect means every NVML query failed
                    // (the Nvml arm's failure mode, unlike gfxinfo's zeros).
                    let dead = match &out {
                        None => handle.is_some(),
                        Some(v) => !v.is_empty() && v.iter().all(|g| g.mem_total_bytes == 0),
                    };
                    if dead {
                        handle = None;
                        cached_procs = None;
                    }
                    let _ = reply.send(out.filter(|v| !v.is_empty()));
                }
                Request::Procs(reply) => {
                    if let Some((at, cached)) = &cached_procs
                        && at.elapsed() < Duration::from_secs(1)
                    {
                        let _ = reply.send(cached.clone());
                        continue;
                    }
                    let out = match handle.as_ref() {
                        Some(h) => collect_procs_from(h, &mut last_seen),
                        None => std::collections::HashMap::new(),
                    };
                    cached_procs = Some((Instant::now(), out.clone()));
                    let _ = reply.send(out);
                }
            }
        }
    }

    #[cfg(test)]
    mod probe_tests {
        use super::*;

        /// The journal allowlist mapping, without needing a GPU.
        #[test]
        fn err_kinds_are_allowlisted() {
            use nvml_wrapper::error::NvmlError::*;
            assert_eq!(err_kind(&LibRmVersionMismatch), "version-mismatch");
            assert_eq!(err_kind(&DriverNotLoaded), "driver-not-loaded");
            assert_eq!(err_kind(&LibraryNotFound), "library-not-found");
            assert_eq!(err_kind(&NoPermission), "no-permission");
            assert!(err_rank("version-mismatch") > err_rank("unknown"));
            let mut best = None;
            note_err(&mut best, &DriverNotLoaded);
            note_err(&mut best, &LibRmVersionMismatch);
            assert_eq!(best, Some("version-mismatch"));
        }

        #[test]
        fn probe_smoke_without_gpu_hardware() {
            // On a host with no usable NVML this must return None, not
            // panic; on an NVIDIA host it may return a handle. Either
            // way the ProbeInfo stays in allowlisted shapes.
            let (handle, info) = probe();
            assert!(matches!(
                info.source,
                "soname" | "pin" | "discovered" | "default" | "gfx" | "none"
            ));
            assert!(!info.lib_basename.contains('/'));
            if handle.is_none() {
                assert_eq!(info.source, "none");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn touch(path: &Path) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(path, b"").unwrap();
    }

    fn names(paths: &[PathBuf]) -> Vec<String> {
        paths
            .iter()
            .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
            .collect()
    }

    fn sample(pid: u32, sm: u32, mem: u32) -> GpuUtilSample {
        GpuUtilSample {
            pid,
            sm_util: sm,
            mem_util: mem,
        }
    }

    fn vram(pid: u32, v: Option<u64>) -> GpuVramEntry {
        GpuVramEntry { pid, vram_bytes: v }
    }

    #[test]
    fn merge_gpu_procs_mean_clamp_and_dedupe() {
        let samples = [sample(42, 10, 3), sample(42, 20, 6), sample(42, 150, 200)];
        let compute = [vram(42, Some(1000)), vram(42, Some(2000))];
        let graphics = [vram(42, Some(3000))];
        let got = merge_gpu_procs(0, &samples, &compute, &graphics);
        assert_eq!(got.len(), 1);
        let (_, g) = &got[0];
        assert_eq!(g.device_index, 0);
        // Mean (10+20+150)/3 = 60; mem (3+6+200)/3 = 69.666.. clamped? no, <100.
        assert!((g.sm_pct.unwrap() - 60.0).abs() < 0.001);
        assert!((g.mem_pct.unwrap() - 69.6667).abs() < 0.001);
        // First non-null VRAM wins; never summed across rows.
        assert_eq!(g.vram_bytes, Some(1000));
    }

    #[test]
    fn merge_gpu_procs_clamps_above_100() {
        let got = merge_gpu_procs(1, &[sample(1, 150, 250)], &[], &[]);
        assert_eq!(got[0].1.sm_pct, Some(100.0));
        assert_eq!(got[0].1.mem_pct, Some(100.0));
    }

    #[test]
    fn merge_gpu_procs_null_vram_prefers_non_null_and_keeps_absent() {
        // Compute says unavailable, graphics has a value: non-null wins.
        let got = merge_gpu_procs(
            0,
            &[sample(7, 5, 1)],
            &[vram(7, None)],
            &[vram(7, Some(512))],
        );
        assert_eq!(got[0].1.vram_bytes, Some(512));
        // Null everywhere: sm present, vram absent (never zero).
        let got = merge_gpu_procs(0, &[sample(8, 5, 1)], &[vram(8, None)], &[]);
        assert_eq!(got[0].1.vram_bytes, None);
        assert_eq!(got[0].1.sm_pct, Some(5.0));
        // A null-only VRAM pid with no sample yields no entry.
        let got = merge_gpu_procs(0, &[], &[vram(9, None)], &[]);
        assert!(got.is_empty());
    }

    /// No-hardware smoke: `collect_gpu_procs` must return (empty or
    /// populated, never panic/hang) on any host, GPU or not.
    #[tokio::test]
    async fn collect_gpu_procs_smoke_without_hardware_requirement() {
        let _ = collect_gpu_procs().await;
    }

    #[test]
    fn merge_gpu_procs_vram_only_and_multi_device_and_empty() {
        // VRAM only: entry with no sm/mem.
        let got = merge_gpu_procs(2, &[], &[vram(3, Some(42))], &[]);
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].1.device_index, 2);
        assert_eq!(got[0].1.sm_pct, None);
        assert_eq!(got[0].1.vram_bytes, Some(42));
        // Multi-device calls keep their own device_index.
        let g0 = merge_gpu_procs(0, &[sample(1, 1, 1)], &[], &[]);
        let g1 = merge_gpu_procs(1, &[sample(1, 2, 2)], &[], &[]);
        assert_eq!(g0[0].1.device_index, 0);
        assert_eq!(g1[0].1.device_index, 1);
        // Empty inputs: empty result.
        assert!(merge_gpu_procs(0, &[], &[], &[]).is_empty());
    }

    #[test]
    fn lib_version_suffix_parsing() {
        assert_eq!(parse_lib_version("libnvidia-ml.so.1"), Some(vec![1]));
        assert_eq!(
            parse_lib_version("libnvidia-ml.so.580.196.07"),
            Some(vec![580, 196, 7])
        );
        assert_eq!(parse_lib_version("libnvidia-ml.so"), None);
        assert_eq!(parse_lib_version("libnvidia-ml.so."), None);
        assert_eq!(parse_lib_version("libnvidia-ml.so.580a"), None);
        assert_eq!(parse_lib_version("libnvidia-ml.so.580..1"), None);
        assert_eq!(parse_lib_version("libcuda.so.580.1"), None);
        assert_eq!(
            parse_kernel_version("580.196.07\n"),
            Some("580.196.07".into())
        );
        assert_eq!(parse_kernel_version(""), None);
        assert_eq!(parse_kernel_version("bad/value"), None);
    }

    #[test]
    fn discover_candidates_orders_and_filters() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_path_buf();
        touch(&root.join("libnvidia-ml.so.580.196.07"));
        touch(&root.join("libnvidia-ml.so.595.91.07"));
        touch(&root.join("libnvidia-ml.so.1"));
        touch(&root.join("libnvidia-ml.so"));
        touch(&root.join("libcuda.so.1"));
        touch(&root.join("x86_64-linux-gnu/libnvidia-ml.so.470.57.02"));
        touch(&root.join("x86_64-linux-gnu/nvidia/libnvidia-ml.so.535.1"));
        touch(&root.join("stubs/libnvidia-ml.so.999.99.99"));
        #[cfg(unix)]
        {
            // Same file reached via a second directory must dedupe.
            std::os::unix::fs::symlink(root.clone(), root.join("alias")).unwrap();
        }

        // Kernel-exact first, then newest version first.
        let got = discover_candidates(std::slice::from_ref(&root), Some("595.91.07"));
        let got_names = names(&got);
        assert_eq!(got_names[0], "libnvidia-ml.so.595.91.07", "{got_names:?}");
        assert_eq!(
            got_names,
            vec![
                "libnvidia-ml.so.595.91.07",
                "libnvidia-ml.so.580.196.07",
                "libnvidia-ml.so.535.1",
                "libnvidia-ml.so.470.57.02",
                "libnvidia-ml.so.1",
            ],
            "{got_names:?}"
        );

        // No kernel version: pure version-descending order.
        let got = discover_candidates(std::slice::from_ref(&root), None);
        assert_eq!(names(&got)[0], "libnvidia-ml.so.595.91.07");

        // Missing roots are skipped, not fatal.
        assert!(discover_candidates(&[root.join("nope")], Some("1")).is_empty());
    }

    #[test]
    fn search_roots_and_kernel_version_shape() {
        // Exercises the production root list and sysfs read; values are
        // host-dependent, shapes are not.
        let _ = kernel_module_version();
        #[cfg(target_os = "linux")]
        {
            let roots = search_roots();
            assert!(
                roots.iter().any(|r| r == &PathBuf::from("/usr/lib")),
                "{roots:?}"
            );
            assert!(
                parse_kernel_version(&kernel_module_version().unwrap_or_default()).is_some()
                    || kernel_module_version().is_none()
            );
        }
        #[cfg(not(target_os = "linux"))]
        {
            assert!(search_roots().is_empty());
            assert_eq!(kernel_module_version(), None);
        }
    }

    #[test]
    fn discover_candidates_caps_attempts() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_path_buf();
        for v in 100..120u32 {
            touch(&root.join(format!("libnvidia-ml.so.{v}.1.1")));
        }
        let got = discover_candidates(&[root], Some("119.1.1"));
        assert_eq!(got.len(), 8);
        assert_eq!(names(&got)[0], "libnvidia-ml.so.119.1.1");
    }

    #[test]
    fn backoff_sequence_caps_at_300s() {
        let secs: Vec<u64> = [1u32, 2, 3, 4, 5, 9]
            .iter()
            .map(|n| probe_backoff(*n).as_secs())
            .collect();
        assert_eq!(secs, vec![60, 120, 240, 300, 300, 300]);
    }

    #[test]
    fn journal_line_is_basename_only_and_allowlisted() {
        let info = ProbeInfo {
            source: "pin",
            lib_basename: "/home/op/cache/libnvidia-ml.so.595.91.07".to_string(),
            kernel_version: Some("595.91.07".to_string()),
            err_kind: None,
        };
        let ok = journal_probe_line(&info, true, 2, 0);
        assert!(ok.contains("source=pin"), "{ok}");
        assert!(ok.contains("lib=libnvidia-ml.so.595.91.07"), "{ok}");
        assert!(ok.contains("kernel=595.91.07"), "{ok}");
        assert!(ok.contains("result=ok"), "{ok}");
        assert!(!ok.contains('/'), "journal line leaked a path: {ok}");
        assert!(!ok.contains("cache"), "{ok}");
        assert!(!ok.contains("/home"), "{ok}");

        let fail_info = ProbeInfo {
            source: "none",
            lib_basename: "none".to_string(),
            kernel_version: Some("595.91.07".to_string()),
            err_kind: Some("version-mismatch"),
        };
        let fail = journal_probe_line(&fail_info, false, 4, 60);
        assert!(fail.contains("result=version-mismatch"), "{fail}");
        assert!(fail.contains("next_retry_s=60"), "{fail}");
        assert!(!fail.contains('/'), "{fail}");

        let no_gpu = ProbeInfo {
            source: "none",
            lib_basename: "none".to_string(),
            kernel_version: None,
            err_kind: None,
        };
        let line = journal_probe_line(&no_gpu, false, 3, 60);
        assert!(line.contains("kernel=unknown"), "{line}");
        assert!(line.contains("result=no-gpu"), "{line}");
    }
}
