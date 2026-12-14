//! Opt-in spike recording prototype (issue #56, slice #94).
//!
//! Answers one question: can host-side recording identify the process
//! behind a spike that ended before anyone looked, at a cost an agent
//! can afford? It is a measurement vehicle like `io_sample`, not a
//! shipped wire feature: `ebbtop-agent --spike-record <secs> <path>`
//! samples `/proc` once a second and appends one JSON line per active
//! process per tick to `path`.
//!
//! Stored fields are exactly: timestamp, boot identity, workload key
//! (derived the same way the client derives it, from the cgroup path,
//! which is never stored), pid + start-time identity, comm, CPU ticks
//! and RSS. No arguments, environment, cwd or other paths are read.
//!
//! Bounds are the pilot settings from #56: a one-hour span and a
//! 16 MiB file cap, evicting oldest first when either is reached.
//! Once a cap binds, eviction used to make every tick rewrite the
//! whole file (up to 16 MiB/s); rewrites are now throttled to at
//! most one per [`REWRITE_MIN_TICKS`] ticks, so the file can lag
//! the ring by up to that many ticks while a cap is bound. The
//! final flush of a run syncs via [`Recorder::flush_final`], so a
//! finished recording is exact. Append+flush time is reported in
//! the summary separately from sampler pass time (`pass_us` stays
//! sampler-only), so the cost being measured is not understated. RSS is computed with
//! the host page size (`getpagesize`, cached), not a 4 KiB
//! assumption: a 64K-page host would otherwise understate RSS
//! sixteenfold.
//! On a few-hundred-pid host at 1 Hz with only active processes
//! recorded, the byte cap binds long before the hour does; the
//! offline run in #94 measures by how much. The sampler therefore
//! records only processes at >= 0.5% CPU in the measured window;
//! an idle peer is absent from the record by design, and `coverage`
//! reports the sampled span and gaps so a missing culprit reads as
//! "no evidence", never as a guess.

use std::collections::{HashMap, HashSet, VecDeque};
use std::io::Write;
use std::path::Path;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::io_rate;

pub const MAX_SPAN_MS: i64 = 3_600_000;
pub const MAX_BYTES: usize = 16 * 1024 * 1024;
/// Sampler filter: only processes at or above this CPU share in a
/// window are recorded. Idle processes carry no spike evidence and
/// would spend the byte cap in minutes.
pub const ACTIVE_CPU_PCT: f64 = 0.5;
/// Minimum ticks between whole-file rewrites once a cap binds and
/// eviction forces them. The sampler ticks at 1 Hz, so this bounds
/// rewrite traffic at 16 MiB per 10 s worst case instead of per
/// second. The final flush of a run is exempt (see `flush_final`).
pub const REWRITE_MIN_TICKS: u64 = 10;
const TICKS_PER_SEC: u64 = 100;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Record {
    pub ts_ms: i64,
    pub boot_id: String,
    pub pid: u32,
    pub start_ticks: u64,
    pub comm: String,
    pub workload: String,
    pub cpu_ticks: u64,
    pub rss_kb: u64,
}

/// One sampled process row before recording (sampler output).
#[derive(Debug, Clone)]
pub struct SampleRow {
    pub pid: u32,
    pub start_ticks: u64,
    pub comm: String,
    pub workload: String,
    pub cpu_ticks: u64,
    pub rss_kb: u64,
}

pub struct Recorder {
    boot_id: String,
    records: VecDeque<Record>,
    sizes: VecDeque<usize>,
    bytes: usize,
    flushed: usize,
    evicted_since_flush: bool,
    ticks_since_rewrite: u64,
    rewrites: u64,
    max_span_ms: i64,
    max_bytes: usize,
}

impl Recorder {
    pub fn new(boot_id: String) -> Self {
        Self::with_limits(boot_id, MAX_SPAN_MS, MAX_BYTES)
    }

    pub fn with_limits(boot_id: String, max_span_ms: i64, max_bytes: usize) -> Self {
        Self {
            boot_id,
            records: VecDeque::new(),
            sizes: VecDeque::new(),
            bytes: 0,
            flushed: 0,
            evicted_since_flush: false,
            ticks_since_rewrite: 0,
            rewrites: 0,
            max_span_ms,
            max_bytes,
        }
    }

    pub fn boot_id(&self) -> &str {
        &self.boot_id
    }

    pub fn len(&self) -> usize {
        self.records.len()
    }

    pub fn is_empty(&self) -> bool {
        self.records.is_empty()
    }

    pub fn bytes(&self) -> usize {
        self.bytes
    }

    /// Restore persisted records into the ring (in-server recorder, issue
    /// #137). A restarted agent keeps the bounded history its file already
    /// holds instead of starting blind, and the caps apply to the restored
    /// set exactly as they do to new rows: whatever the bounds evict here
    /// leaves `evicted_since_flush` set, so the next flush rewrites the file
    /// instead of appending to lines the ring no longer holds.
    ///
    /// The restored records count as already flushed: the file they came
    /// from is their persisted form, so the next flush appends only what is
    /// new. Streaming (`impl IntoIterator`) keeps a 16 MiB file off the heap
    /// as one `Vec`.
    pub fn restore(&mut self, records: impl IntoIterator<Item = Record>) {
        for rec in records {
            self.append_record(rec);
        }
        self.flushed = self.records.len();
    }

    fn append_record(&mut self, rec: Record) {
        let size = serde_json::to_string(&rec)
            .map(|s| s.len() + 1)
            .unwrap_or(0);
        self.bytes += size;
        self.records.push_back(rec);
        self.sizes.push_back(size);
        self.evict();
    }

    /// Append one sampler tick (all rows share `ts_ms`).
    pub fn append_rows(&mut self, ts_ms: i64, rows: &[SampleRow]) {
        for r in rows {
            self.append_record(Record {
                ts_ms,
                boot_id: self.boot_id.clone(),
                pid: r.pid,
                start_ticks: r.start_ticks,
                comm: r.comm.clone(),
                workload: r.workload.clone(),
                cpu_ticks: r.cpu_ticks,
                rss_kb: r.rss_kb,
            });
        }
    }

    fn evict(&mut self) {
        loop {
            if self.records.len() <= 1 {
                break;
            }
            let span_over = match (self.records.front(), self.records.back()) {
                (Some(f), Some(l)) => l.ts_ms - f.ts_ms > self.max_span_ms,
                _ => false,
            };
            if !span_over && self.bytes <= self.max_bytes {
                break;
            }
            self.records.pop_front();
            self.bytes -= self.sizes.pop_front().unwrap_or(0);
            self.flushed = self.flushed.saturating_sub(1);
            self.evicted_since_flush = true;
        }
    }

    /// Persist buffered records to `path` (mode 0600). Appends only new
    /// lines unless eviction happened since the last flush, in which
    /// case the file is rewritten (via a sibling tmp + rename) so it
    /// never claims records the ring no longer holds. Once a cap is
    /// bound and eviction happens every tick, rewrites are throttled
    /// to one per [`REWRITE_MIN_TICKS`] ticks: between rewrites the
    /// file lags the ring (it may still hold already-evicted lines
    /// and lacks the newest records). [`Self::flush_final`] syncs
    /// the file to the ring at the end of a run in all cases.
    pub fn flush(&mut self, path: &Path) -> std::io::Result<()> {
        self.flush_inner(path, false)
    }

    /// Syncs the file to the ring regardless of the throttle:
    /// rewrites when eviction has happened since the last rewrite,
    /// appends otherwise. Use once at the end of a run.
    pub fn flush_final(&mut self, path: &Path) -> std::io::Result<()> {
        self.flush_inner(path, true)
    }

    /// Whole-file rewrites performed so far (diagnostic for the
    /// throttle in [`Self::flush`]).
    pub fn rewrites(&self) -> u64 {
        self.rewrites
    }

    fn flush_inner(&mut self, path: &Path, force: bool) -> std::io::Result<()> {
        use std::fs::OpenOptions;
        #[cfg(unix)]
        let mut opts = {
            use std::os::unix::fs::OpenOptionsExt;
            let mut o = OpenOptions::new();
            o.mode(0o600);
            o
        };
        #[cfg(not(unix))]
        let mut opts = OpenOptions::new();
        self.ticks_since_rewrite += 1;
        if self.evicted_since_flush || !path.exists() {
            if !force && path.exists() && self.ticks_since_rewrite < REWRITE_MIN_TICKS {
                // Throttled: the file lags the ring until the next
                // rewrite (or flush_final). flushed/evicted state is
                // left untouched so the eventual rewrite sees it.
                return Ok(());
            }
            let mut tmp_os = path.as_os_str().to_owned();
            tmp_os.push(".tmp");
            let tmp = Path::new(&tmp_os);
            {
                let mut f = opts.write(true).create(true).truncate(true).open(tmp)?;
                for rec in &self.records {
                    writeln!(f, "{}", serde_json::to_string(rec).unwrap_or_default())?;
                }
            }
            std::fs::rename(tmp, path)?;
            self.rewrites += 1;
            self.ticks_since_rewrite = 0;
        } else if self.flushed < self.records.len() {
            let mut f = opts.append(true).create(true).open(path)?;
            for rec in self.records.iter().skip(self.flushed) {
                writeln!(f, "{}", serde_json::to_string(rec).unwrap_or_default())?;
            }
        }
        self.flushed = self.records.len();
        self.evicted_since_flush = false;
        Ok(())
    }

    /// Records for one process identity (pid + start ticks). A reused
    /// pid has a different start tick and never merges into these.
    pub fn records_for(&self, pid: u32, start_ticks: u64) -> Vec<&Record> {
        self.records
            .iter()
            .filter(|r| r.pid == pid && r.start_ticks == start_ticks)
            .collect()
    }

    /// Peak CPU rate for one identity: the largest tick delta between
    /// consecutive samples, with its elapsed window.
    pub fn peak_rate(&self, pid: u32, start_ticks: u64) -> Option<(u64, u64)> {
        let recs = self.records_for(pid, start_ticks);
        let mut best: Option<(u64, u64)> = None;
        for w in recs.windows(2) {
            let (a, b) = (w[0], w[1]);
            if b.ts_ms <= a.ts_ms || b.cpu_ticks < a.cpu_ticks {
                continue;
            }
            let cand = (b.cpu_ticks - a.cpu_ticks, (b.ts_ms - a.ts_ms) as u64);
            if best.is_none_or(|(bd, _)| cand.0 > bd) {
                best = Some(cand);
            }
        }
        best
    }

    /// Strongest identity overall: (pid, start_ticks, delta, elapsed_ms).
    pub fn overall_peak(&self) -> Option<(u32, u64, u64, u64)> {
        let mut ids: HashSet<(u32, u64)> = HashSet::new();
        let mut best: Option<(u32, u64, u64, u64)> = None;
        for r in &self.records {
            ids.insert((r.pid, r.start_ticks));
        }
        for (pid, start) in ids {
            if let Some((d, e)) = self.peak_rate(pid, start)
                && best.is_none_or(|(_, _, bd, _)| d > bd)
            {
                best = Some((pid, start, d, e));
            }
        }
        best
    }

    /// (first_ts, last_ts, gaps over 2s between distinct sample times).
    pub fn coverage(&self) -> (Option<i64>, Option<i64>, Vec<(i64, i64)>) {
        let mut ts: Vec<i64> = self.records.iter().map(|r| r.ts_ms).collect();
        ts.sort_unstable();
        ts.dedup();
        let gaps = ts
            .windows(2)
            .filter_map(|w| (w[1] - w[0] > 2000).then_some((w[0], w[1])))
            .collect();
        (ts.first().copied(), ts.last().copied(), gaps)
    }
}

/// Boot identity from `/proc/sys/kernel/random/boot_id` (empty if unreadable).
pub fn boot_id() -> String {
    std::fs::read_to_string("/proc/sys/kernel/random/boot_id")
        .map(|s| s.trim().to_string())
        .unwrap_or_default()
}

/// Workload key for a cgroup path, mirroring
/// `ebbtop_core::view::workload_key` (the derivation the client applies
/// to the served cgroup path). Duplicated here because ebbtop-core is
/// a dev-dependency of the agent only; a parity test below pins the
/// two against each other. The cgroup path itself is never stored.
fn workload_key_of(cgroup: &str) -> String {
    let segs: Vec<&str> = cgroup.split('/').filter(|s| !s.is_empty()).collect();
    if let Some(s) = segs
        .iter()
        .rev()
        .find(|s| s.ends_with(".service") && !s.starts_with("user@"))
    {
        return (*s).to_string();
    }
    if let Some(id) = segs.iter().rev().find_map(|s| container_id_of(s)) {
        return format!("libpod-{id}");
    }
    if let Some(s) = segs.iter().rev().find(|s| s.ends_with(".scope")) {
        return (*s).to_string();
    }
    String::new()
}

fn container_id_of(segment: &str) -> Option<&str> {
    let rest = segment.strip_prefix("libpod-")?;
    let rest = rest.strip_prefix("payload-").unwrap_or(rest);
    let rest = rest.strip_prefix("conmon-").unwrap_or(rest);
    let rest = rest.strip_suffix(".scope").unwrap_or(rest);
    (rest.len() >= 12 && rest.bytes().all(|b| b.is_ascii_hexdigit())).then_some(rest)
}

fn numeric_pids() -> Vec<u32> {
    let mut out = Vec::new();
    let Ok(dir) = std::fs::read_dir("/proc") else {
        return out;
    };
    for entry in dir.flatten() {
        if let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|n| n.parse::<u32>().ok())
        {
            out.push(pid);
        }
    }
    out
}

fn comm_of(pid: u32) -> String {
    std::fs::read_to_string(format!("/proc/{pid}/comm"))
        .map(|s| s.trim().to_string())
        .unwrap_or_default()
}

fn cgroup_of(pid: u32) -> String {
    let Ok(text) = std::fs::read_to_string(format!("/proc/{pid}/cgroup")) else {
        return String::new();
    };
    // Hierarchy lines are "id:subsystems:path"; the unified (v2) line is
    // the one with empty subsystems, but the last line is authoritative
    // enough for a key derivation that never stores the path itself.
    text.lines()
        .last()
        .and_then(|l| l.rsplit_once(':'))
        .map(|(_, p)| p.to_string())
        .unwrap_or_default()
}

/// Host page size in KiB, queried once. `/proc/<pid>/statm` counts
/// resident pages, so RSS needs this rather than a 4 KiB constant:
/// aarch64 hosts with 16K or 64K pages would otherwise be off by
/// 4x or 16x. Falls back to 4 KiB where the query is unavailable.
fn page_size_kb() -> u64 {
    static PAGE_KB: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *PAGE_KB.get_or_init(|| {
        #[cfg(unix)]
        {
            unsafe extern "C" {
                fn getpagesize() -> std::ffi::c_int;
            }
            // SAFETY: pure query with no arguments or preconditions.
            let bytes = unsafe { getpagesize() };
            if bytes > 0 {
                return ((bytes as u64) / 1024).max(1);
            }
        }
        4
    })
}

fn rss_kb_of_pages(pages: u64, page_kb: u64) -> u64 {
    pages * page_kb
}

fn rss_kb_of(pid: u32) -> u64 {
    // /proc/<pid>/statm second field is resident pages.
    let Ok(text) = std::fs::read_to_string(format!("/proc/{pid}/statm")) else {
        return 0;
    };
    text.split_whitespace()
        .nth(1)
        .and_then(|p| p.parse::<u64>().ok())
        .map(|pages| rss_kb_of_pages(pages, page_size_kb()))
        .unwrap_or(0)
}

/// One sampler pass over `/proc`. `prev` carries (cpu_ticks, ts_ms) per
/// identity so CPU% can be derived; only rows at >= ACTIVE_CPU_PCT are
/// returned. First sight of an identity primes without a row.
pub fn sample_rows(prev: &mut HashMap<(u32, u64), (u64, i64)>, now_ms: i64) -> Vec<SampleRow> {
    let pids = numeric_pids();
    let mut live: HashSet<(u32, u64)> = HashSet::with_capacity(pids.len());
    let mut out = Vec::new();
    for pid in pids {
        let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else {
            continue;
        };
        let Some(start_ticks) = io_rate::start_time_ticks(&stat) else {
            continue;
        };
        let ident = (pid, start_ticks);
        live.insert(ident);
        // Tokens after the closing paren of comm: state is token 0, so
        // utime (field 14) is token 11 and stime (field 15) is token 12.
        let Some(rest) = stat.rsplit_once(')').map(|(_, r)| r) else {
            continue;
        };
        let toks: Vec<&str> = rest.split_whitespace().collect();
        let (Some(utime), Some(stime)) = (
            toks.get(11).and_then(|t| t.parse::<u64>().ok()),
            toks.get(12).and_then(|t| t.parse::<u64>().ok()),
        ) else {
            continue;
        };
        let cpu_ticks = utime + stime;
        let pct = match prev.get(&ident) {
            Some(&(pt, pts)) if now_ms > pts => {
                let elapsed = (now_ms - pts) as f64 / 1000.0;
                (cpu_ticks.saturating_sub(pt) as f64) / (elapsed * TICKS_PER_SEC as f64) * 100.0
            }
            _ => f64::NAN,
        };
        prev.insert(ident, (cpu_ticks, now_ms));
        // NaN (first sighting, no previous sample) compares unordered
        // and is skipped, exactly like a below-threshold value.
        if pct
            .partial_cmp(&ACTIVE_CPU_PCT)
            .is_none_or(|o| o == std::cmp::Ordering::Less)
        {
            continue;
        }
        out.push(SampleRow {
            pid,
            start_ticks,
            comm: comm_of(pid),
            workload: workload_key_of(&cgroup_of(pid)),
            cpu_ticks,
            rss_kb: rss_kb_of(pid),
        });
    }
    prev.retain(|k, _| live.contains(k));
    out
}

pub struct Summary {
    pub ticks: u64,
    pub records: usize,
    pub bytes: usize,
    /// Sampler pass time only (excludes flushing).
    pub pass_us_max: u64,
    pub pass_us_avg: u64,
    /// Flush time, measured separately so the recorder's total
    /// cost is not understated by the sampler-only pass figures.
    /// Covers the append step too (serialization + eviction):
    /// the timer starts before `append_rows`.
    pub flush_us_max: u64,
    pub flush_us_avg: u64,
    /// Whole-file rewrites performed, including the initial
    /// creation; the post-cap throttle bounds the rest.
    pub rewrites: u64,
    pub peak: Option<(u32, u64, u64, u64)>,
}

/// Run the sampler for `secs` seconds, appending to `path` each tick.
/// Returns the run summary (also printed by the command caller).
/// The `secs` check runs before flushing, so flush time does not
/// eat into the recording window.
pub fn run_loop(secs: u64, path: &Path) -> std::io::Result<Summary> {
    let mut recorder = Recorder::new(boot_id());
    let mut prev: HashMap<(u32, u64), (u64, i64)> = HashMap::new();
    let start = Instant::now();
    let now_ms = |start: Instant| -> i64 {
        // Epoch-ish monotonic base: wall ms is fine for a prototype
        // record; gaps and spans only compare within one file.
        let wall = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0);
        let _ = start;
        wall
    };
    // Prime: first sight of each identity has no rate yet.
    let _ = sample_rows(&mut prev, now_ms(start));
    let mut ticks = 0u64;
    let mut pass_us_total: u64 = 0;
    let mut pass_us_max: u64 = 0;
    let mut flush_us_total: u64 = 0;
    let mut flush_us_max: u64 = 0;
    loop {
        std::thread::sleep(Duration::from_millis(1000));
        ticks += 1;
        let t0 = Instant::now();
        let rows = sample_rows(&mut prev, now_ms(start));
        let pass_us = t0.elapsed().as_micros() as u64;
        pass_us_total += pass_us;
        pass_us_max = pass_us_max.max(pass_us);
        // Timed from here so append_rows (serialization + eviction)
        // is counted in the flush figures, not lost between the
        // pass window and the flush.
        let ft0 = Instant::now();
        recorder.append_rows(now_ms(start), &rows);
        let done = start.elapsed().as_secs() >= secs;
        if done {
            recorder.flush_final(path)?;
        } else {
            recorder.flush(path)?;
        }
        let flush_us = ft0.elapsed().as_micros() as u64;
        flush_us_total += flush_us;
        flush_us_max = flush_us_max.max(flush_us);
        if done {
            break;
        }
    }
    Ok(Summary {
        ticks,
        records: recorder.len(),
        bytes: recorder.bytes(),
        pass_us_max,
        pass_us_avg: pass_us_total.checked_div(ticks).unwrap_or(0),
        flush_us_max,
        flush_us_avg: flush_us_total.checked_div(ticks).unwrap_or(0),
        rewrites: recorder.rewrites(),
        peak: recorder.overall_peak(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rec(ts: i64, pid: u32, start: u64, ticks: u64) -> Record {
        Record {
            ts_ms: ts,
            boot_id: "boot-test".into(),
            pid,
            start_ticks: start,
            comm: format!("proc{pid}"),
            workload: "host".into(),
            cpu_ticks: ticks,
            rss_kb: 1024,
        }
    }

    #[test]
    fn span_cap_evicts_oldest_first() {
        let mut r = Recorder::with_limits("b".into(), 10_000, usize::MAX);
        for i in 0..12 {
            r.append_record(rec(i * 1000, 1, 1, i as u64));
        }
        // Span of retained records (first..last) is within the cap.
        let (first, last, _) = r.coverage();
        assert!(last.unwrap() - first.unwrap() <= 10_000);
        assert_eq!(r.records.front().unwrap().ts_ms, 1000);
    }

    #[test]
    fn byte_cap_evicts_oldest_first() {
        let mut r = Recorder::with_limits("b".into(), i64::MAX, 400);
        for i in 0..40 {
            r.append_record(rec(i, 1, 1, i as u64));
        }
        assert!(r.bytes() <= 400, "bytes {} over cap", r.bytes());
        assert!(r.len() > 1);
    }

    #[test]
    fn pid_reuse_identities_stay_separate() {
        let mut r = Recorder::new("b".into());
        r.append_record(rec(0, 7, 111, 0));
        r.append_record(rec(1000, 7, 222, 50));
        r.append_record(rec(2000, 7, 111, 500));
        r.append_record(rec(3000, 7, 222, 60));
        assert_eq!(r.records_for(7, 111).len(), 2);
        assert_eq!(r.records_for(7, 222).len(), 2);
        // Peak for the first identity ignores the reused pid's samples.
        assert_eq!(r.peak_rate(7, 111), Some((500, 2000)));
        assert_eq!(r.peak_rate(7, 222), Some((10, 2000)));
    }

    #[test]
    fn serialized_fields_are_exactly_the_record() {
        let v: serde_json::Value = serde_json::to_value(rec(1, 2, 3, 4)).expect("serializes");
        let keys: std::collections::BTreeSet<&str> =
            v.as_object().unwrap().keys().map(String::as_str).collect();
        let want: std::collections::BTreeSet<&str> = [
            "ts_ms",
            "boot_id",
            "pid",
            "start_ticks",
            "comm",
            "workload",
            "cpu_ticks",
            "rss_kb",
        ]
        .into_iter()
        .collect();
        assert_eq!(keys, want);
    }

    #[test]
    fn flush_after_eviction_rewrites_without_stale_lines() {
        let dir = std::env::temp_dir().join(format!("ebbtop-recorder-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("rec.jsonl");
        let mut r = Recorder::with_limits("b".into(), 1500, usize::MAX);
        for i in 0..4 {
            r.append_record(rec(i * 1000, 1, 1, i as u64));
        }
        r.flush(&path).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(
            lines.len(),
            r.len(),
            "file holds exactly the retained records"
        );
        let got: Vec<Record> = lines
            .iter()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(
            got.first().unwrap().ts_ms,
            2000,
            "oldest evicted from file too"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn rewrites_throttle_after_cap_binds_and_final_flush_syncs() {
        let dir = std::env::temp_dir().join(format!(
            "ebbtop-recorder-test-{}-throttle",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("rec-throttle.jsonl");
        let _ = std::fs::remove_file(&path);
        // 400-byte cap: eviction binds within the first few ticks and
        // then on every tick, which is exactly the rewrite-per-tick
        // case the throttle exists for.
        let mut r = Recorder::with_limits("b".into(), i64::MAX, 400);
        for i in 0..35 {
            r.append_record(rec(i, 1, 1, i as u64));
            r.flush(&path).unwrap();
        }
        assert_eq!(
            r.rewrites(),
            4,
            "creation + one rewrite per REWRITE_MIN_TICKS over 35 ticks"
        );
        r.flush_final(&path).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        let got: Vec<Record> = text
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(got.len(), r.len(), "final flush must sync file to ring");
        assert_eq!(
            got.first().unwrap().ts_ms,
            r.records.front().unwrap().ts_ms,
            "no stale (evicted) lines after the final flush"
        );
        assert_eq!(
            got.last().unwrap().ts_ms,
            r.records.back().unwrap().ts_ms,
            "final flush must include the newest records"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn rss_conversion_uses_host_page_size() {
        assert_eq!(rss_kb_of_pages(10, 4), 40, "4K pages");
        assert_eq!(rss_kb_of_pages(10, 16), 160, "16K pages");
        assert_eq!(rss_kb_of_pages(10, 64), 640, "64K pages");
        assert!(page_size_kb() >= 1, "host page size must resolve");
    }

    #[test]
    fn coverage_reports_gaps_over_two_seconds() {
        let mut r = Recorder::new("b".into());
        for ts in [0, 1000, 2000, 7000] {
            r.append_record(rec(ts, 1, 1, 0));
        }
        let (first, last, gaps) = r.coverage();
        assert_eq!(first, Some(0));
        assert_eq!(last, Some(7000));
        assert_eq!(gaps, vec![(2000, 7000)]);
    }

    #[test]
    fn workload_key_matches_the_client_derivation() {
        // ebbtop-core is a dev-dependency: this parity pin is the test
        // that keeps the agent-local copy from drifting.
        for path in [
            "/user.slice/user-1000.slice/user@1000.service/app.slice/atlas-db.service",
            "/system.slice/ebbtop-agent.service",
            "/machine.slice/libpod-0123456789abcdef0123.scope",
            "/user.slice/user-1000.slice/session-3.scope",
            "/",
            "",
        ] {
            assert_eq!(
                workload_key_of(path),
                ebbtop_core::view::workload_key(path),
                "workload key drift for {path:?}"
            );
        }
    }
}
