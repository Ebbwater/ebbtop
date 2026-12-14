//! In-server spike recording and its read path (issue #137, parent #56).
//!
//! The prototype in [`crate::recorder`] answers "which process burned the
//! CPU while nobody was looking" from a standalone CLI run. This module makes
//! it an **opt-in server feature** with a read path, and nothing else
//! changes: the record shape (exactly the eight proven fields), the 1 Hz
//! cadence, the >= 0.5 % CPU filter, the `(pid, start_ticks)` identity, the
//! 0600 file mode and the oldest-first eviction are the prototype's.
//!
//! # Off by default, and free when off
//!
//! [`ENV_SWITCH`] (`EBBTOP_AGENT_SPIKE_RECORD`) is the only way to turn
//! recording on; unset, empty, `0` and every other value keep it off. With
//! it off [`spawn`] returns `None` before it touches anything: no thread, no
//! `/proc` walk, no file, no task in the agent — the metrics path pays
//! nothing at all. That is asserted by a test, not just claimed here.
//!
//! # What is stored
//!
//! One JSON line per active process per tick, exactly the eight fields of
//! [`crate::recorder::Record`]: `ts_ms`, `boot_id`, `pid`, `start_ticks`,
//! `comm`, `workload`, `cpu_ticks`, `rss_kb`. Arguments, environment, cwd
//! and other paths are never read, so they cannot be stored. The file lives
//! under the agent's own state directory ([`crate::pairing::state_dir`]),
//! mode 0600, and is bounded by [`crate::recorder::MAX_SPAN_MS`] and
//! [`crate::recorder::MAX_BYTES`] with oldest-first eviction.
//!
//! # Bounds, and which one binds
//!
//! Measured in #94 on an 8-core host with ~270 pids: 6-8 active records per
//! tick at ~188 B each is **4.1-5.5 MB/h**, so the **1 h span cap binds long
//! before the 16 MiB byte cap** (16 MiB would take 3.1-3.9 h at those
//! rates). Breakeven needs ~4660 B/s, i.e. **~25 active identities sustained
//! for an hour** — true only on a host that always has that many processes
//! at >= 0.5 % CPU. Both caps are therefore enforced and both are reported
//! in the reply, so a client never has to guess which one shaped the data.
//!
//! # Deletion
//!
//! Deletion is host-local only: `ebbtop-agent --spike-record-clear` (see
//! [`clear`]). There is no remote deletion surface — a client can read
//! observations (operator token only) but cannot delete them. A recorder
//! that is already running honours a deleted file at its next tick: it
//! starts a fresh ring rather than rewriting the records the operator
//! removed.

use std::collections::{HashMap, VecDeque};
use std::io::BufRead;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::recorder::{self, Record, Recorder, SampleRow};

/// The one switch that turns in-server recording on. Truthy values are
/// `1`, `true`, `yes`, `on` (case-insensitive, surrounding space ignored);
/// everything else — including unset, empty and `0` — is off.
pub const ENV_SWITCH: &str = "EBBTOP_AGENT_SPIKE_RECORD";

/// File name under the agent's state directory. One bounded file, not one
/// per boot: records carry `boot_id`, so a reader can still tell boots
/// apart, and deletion is a single unlink.
pub const FILE_NAME: &str = "spike-observations.jsonl";

/// The WebSocket request text. Additive and version-gated exactly like
/// `get_container_labels`: an agent that predates it does not know the call
/// and sends no reply at all, so a client gates on `agent_version` and
/// treats silence as "not supported".
pub const QUERY: &str = "get_spike_observations";

/// Reply schema marker. Bumped only for a breaking change to the reply
/// shape; additive fields do not move it.
pub const SCHEMA: &str = "ebbtop.spike_observations/1";

/// Sampler period. 1 Hz, as measured in #94 (1004.5-1005.1 ms in practice).
pub const TICK_MS: u64 = 1000;

/// Most raw records one reply carries. The file can hold ~25 000 of them
/// (an hour at the measured rate), which is a 5 MB frame; the reply returns
/// the most recent [`MAX_REPLY_RECORDS`] in file order and says so in
/// `records_truncated`. Per-identity peaks are computed over the **whole**
/// file, so a truncated reply never distorts which identity peaked.
pub const MAX_REPLY_RECORDS: usize = 4096;

/// Consecutive write failures before the background task gives up. A state
/// directory that has gone away (uninstall, operator `rm -r`) must not turn
/// into one journal line per second forever.
const MAX_WRITE_FAILURES: u32 = 5;

/// Is recording on for this switch value?
///
/// Deliberately a pure function of the value so the rule is testable
/// without touching the process environment, and deliberately
/// fail-safe: a typo (`EBBTOP_AGENT_SPIKE_RECORD=0n`) reads as off rather
/// than silently recording a host.
pub fn enabled(value: Option<&str>) -> bool {
    matches!(
        value
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase()
            .as_str(),
        "1" | "true" | "yes" | "on"
    )
}

/// [`enabled`] applied to this process's environment.
pub fn enabled_from_env() -> bool {
    enabled(std::env::var(ENV_SWITCH).ok().as_deref())
}

/// The observation file for one state directory.
pub fn path_in(state_dir: &Path) -> PathBuf {
    state_dir.join(FILE_NAME)
}

/// Wall-clock milliseconds, the `ts_ms` the prototype records.
fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// Create the state directory if it is missing (0700 when created), the
/// same rule `PairingStore` applies. An existing directory keeps the mode
/// its owner chose.
fn ensure_state_dir(dir: Option<&Path>) -> std::io::Result<()> {
    let Some(dir) = dir else { return Ok(()) };
    if dir.is_dir() {
        return Ok(());
    }
    std::fs::create_dir_all(dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
    }
    Ok(())
}

/// Re-assert mode 0600 on the observation file. `Recorder::flush` already
/// creates it 0600; this covers a file an operator created by hand with
/// looser permissions. Best effort: a failure here is not worth losing the
/// tick over.
fn harden_mode(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
    }
    #[cfg(not(unix))]
    let _ = path;
}

/// Every line of the observation file, streaming. A missing file is an
/// empty iterator: a host that never recorded is not an error.
fn record_lines(path: &Path) -> impl Iterator<Item = std::io::Result<String>> {
    std::fs::File::open(path)
        .ok()
        .into_iter()
        .flat_map(|f| std::io::BufReader::new(f).lines())
}

/// One in-server recorder: the prototype's ring plus the file it owns, the
/// sampler baseline, and the two rules the server adds (restore on start,
/// honour a deleted file).
pub struct ServerRecorder {
    path: PathBuf,
    boot_id: String,
    recorder: Recorder,
    prev: HashMap<(u32, u64), (u64, i64)>,
    wrote_any: bool,
    first_flush: bool,
}

impl ServerRecorder {
    /// Open (or create) the observation file at `path`, restoring whatever
    /// it already holds into the ring so the caps apply to the file and not
    /// only to this run's rows.
    pub fn new(path: impl Into<PathBuf>) -> std::io::Result<Self> {
        let path = path.into();
        ensure_state_dir(path.parent())?;
        let boot_id = recorder::boot_id();
        let mut recorder = Recorder::new(boot_id.clone());
        recorder.restore(
            record_lines(&path)
                .filter_map(|l| l.ok())
                .filter_map(|l| serde_json::from_str::<Record>(&l).ok()),
        );
        Ok(Self {
            path,
            boot_id,
            recorder,
            prev: HashMap::new(),
            wrote_any: false,
            first_flush: true,
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Records currently retained (the ring, not the file).
    pub fn len(&self) -> usize {
        self.recorder.len()
    }

    pub fn is_empty(&self) -> bool {
        self.recorder.is_empty()
    }

    /// One sampler tick at `now_ms`: walk `/proc`, append every process at
    /// or above 0.5 % CPU, persist. The first tick of a run only primes — an
    /// identity seen for the first time has no CPU rate yet and produces no
    /// row — which is the documented sub-second blind spot, not a bug.
    pub fn tick(&mut self, now_ms: i64) -> std::io::Result<()> {
        let rows = recorder::sample_rows(&mut self.prev, now_ms);
        self.record_rows(now_ms, &rows)
    }

    /// Append already-sampled rows for one tick and persist them. Split
    /// from [`Self::tick`] so the write path is testable without `/proc`.
    pub fn record_rows(&mut self, ts_ms: i64, rows: &[SampleRow]) -> std::io::Result<()> {
        // A file that vanished after we wrote it was deleted on purpose
        // (`--spike-record-clear`, or an operator's `rm`): start a fresh
        // ring rather than rewriting the records that were just removed.
        // `wrote_any` keeps the very first tick — where the file simply does
        // not exist yet — from being read as a deletion.
        if self.wrote_any && !self.path.exists() {
            self.recorder = Recorder::new(self.boot_id.clone());
            self.first_flush = true;
        }
        self.recorder.append_rows(ts_ms, rows);
        // The first flush of a run is unconditional: a restore that evicted
        // anything must not wait out the rewrite throttle with stale lines
        // still in the file.
        if self.first_flush {
            self.recorder.flush_final(&self.path)?;
            self.first_flush = false;
        } else {
            self.recorder.flush(&self.path)?;
        }
        harden_mode(&self.path);
        self.wrote_any = true;
        Ok(())
    }

    /// Sync the file to the ring regardless of the rewrite throttle. Used
    /// when the background task stops, so a stopped recording is exact.
    pub fn finish(&mut self) -> std::io::Result<()> {
        self.recorder.flush_final(&self.path)?;
        harden_mode(&self.path);
        Ok(())
    }
}

/// A running recorder thread. Held by `main` for the life of the server;
/// [`Self::stop`] exists for tests and for a future graceful shutdown.
pub struct RecorderTask {
    stop: Arc<AtomicBool>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl RecorderTask {
    /// Ask the task to stop at its next tick and wait for it. The final
    /// flush runs, so the file matches the ring when this returns.
    pub fn stop(mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

/// Start the background recorder, or do nothing at all.
///
/// `enabled` false returns `None` **before** any directory is touched, any
/// file is opened or any thread is created: recording off costs the agent
/// one boolean read, and the metrics sampling path is untouched.
pub fn spawn(state_dir: &Path, enabled: bool) -> Option<RecorderTask> {
    if !enabled {
        return None;
    }
    let path = path_in(state_dir);
    let stop = Arc::new(AtomicBool::new(false));
    let flag = stop.clone();
    let handle = match std::thread::Builder::new()
        .name("ebbtop-spike-record".into())
        .spawn(move || run(path, flag))
    {
        Ok(h) => h,
        Err(_) => {
            crate::kill::journal_line(
                "ebbtop spike record unavailable: the recorder thread could not be started",
            );
            return None;
        }
    };
    Some(RecorderTask {
        stop,
        handle: Some(handle),
    })
}

/// The task body: sample at 1 Hz until stopped. Never panics the agent and
/// never spams: a state directory that stops being writable ends the task
/// after [`MAX_WRITE_FAILURES`] consecutive failures, with one journal line
/// built from fixed strings (no path, no record content).
fn run(path: PathBuf, stop: Arc<AtomicBool>) {
    let mut rec = match ServerRecorder::new(&path) {
        Ok(r) => r,
        Err(_) => {
            crate::kill::journal_line(
                "ebbtop spike record unavailable: the state directory is not writable",
            );
            return;
        }
    };
    let mut failures = 0u32;
    let mut next = Instant::now();
    while !stop.load(Ordering::Relaxed) {
        next += Duration::from_millis(TICK_MS);
        // Sleep in slices so a stop is prompt without shortening the tick.
        while Instant::now() < next && !stop.load(Ordering::Relaxed) {
            std::thread::sleep(Duration::from_millis(50));
        }
        if stop.load(Ordering::Relaxed) {
            break;
        }
        match rec.tick(now_ms()) {
            Ok(()) => failures = 0,
            Err(_) => {
                failures += 1;
                if failures >= MAX_WRITE_FAILURES {
                    crate::kill::journal_line(
                        "ebbtop spike record stopped: the observation file could not be written",
                    );
                    return;
                }
            }
        }
    }
    let _ = rec.finish();
}

/// Delete the observation file (host-local `--spike-record-clear`).
/// Returns whether a file was there to delete; a missing file is success.
/// A stray `.tmp` sibling from an interrupted rewrite is removed too, so
/// "deleted" really means nothing is left behind.
pub fn clear(state_dir: &Path) -> std::io::Result<bool> {
    let path = path_in(state_dir);
    let mut tmp_os = path.as_os_str().to_owned();
    tmp_os.push(".tmp");
    match std::fs::remove_file(Path::new(&tmp_os)) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    match std::fs::remove_file(&path) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}

// ---- Reply shape ---------------------------------------------------------

/// The two retention bounds, reported so a client never guesses which one
/// shaped the data it is looking at.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Bounds {
    #[serde(default)]
    pub max_span_ms: i64,
    #[serde(default)]
    pub max_bytes: u64,
}

/// What the file actually covers. `gaps` are pairs of adjacent sample
/// timestamps more than 2 s apart (the prototype's rule): a tick in which
/// no process was at >= 0.5 % CPU leaves no timestamp at all, so it shows
/// up here as a gap rather than as an empty stretch of evidence.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Coverage {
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

/// One process incarnation. Identity is `(boot_id, pid, start_ticks)`:
/// within one boot that is the `(pid, start_ticks)` pair #94 proved, and
/// carrying `boot_id` keeps two boots from ever merging on a coincidental
/// `start_ticks`. A recycled pid is a different identity and inherits
/// nothing from the one before it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct IdentitySummary {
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

/// The `get_spike_observations` reply. Every field is present and every
/// field is optional on the decode side (`#[serde(default)]` throughout),
/// so an older client decodes a newer agent and a newer client decodes an
/// older reply without guessing.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ObservationsReply {
    #[serde(default)]
    pub schema: String,
    #[serde(default)]
    pub agent_version: String,
    /// `"on"` or `"off"` — the switch, not whether the file has rows. A
    /// host that recorded earlier and was then turned off still answers
    /// with its old observations and `recording: "off"`.
    #[serde(default)]
    pub recording: String,
    /// This host's current boot id (the newest records' boot).
    #[serde(default)]
    pub boot_id: String,
    #[serde(default)]
    pub bounds: Bounds,
    #[serde(default)]
    pub coverage: Coverage,
    /// Per-identity summaries over the whole file, strongest peak first.
    #[serde(default)]
    pub identities: Vec<IdentitySummary>,
    /// The most recent records in file order (bounded by
    /// [`MAX_REPLY_RECORDS`]).
    #[serde(default)]
    pub records: Vec<Record>,
    /// Records in the file, including any beyond [`MAX_REPLY_RECORDS`].
    #[serde(default)]
    pub records_total: u64,
    #[serde(default)]
    pub records_truncated: bool,
    /// Lines that did not parse — an interrupted record. Counted, never
    /// guessed at: a truncated last line is a real possibility after a
    /// SIGTERM.
    #[serde(default)]
    pub records_unreadable: u64,
}

/// Running aggregate for one identity while streaming the file.
#[derive(Default)]
struct IdentityAcc {
    comm: String,
    workload: String,
    first_ts: i64,
    last_ts: i64,
    samples: u64,
    rss_first: u64,
    rss_last: u64,
    prev_ts: Option<i64>,
    prev_cpu: u64,
    best: Option<(u64, u64)>,
}

impl IdentityAcc {
    fn push(&mut self, rec: &Record) {
        if self.samples == 0 {
            self.comm = rec.comm.clone();
            self.workload = rec.workload.clone();
            self.first_ts = rec.ts_ms;
            self.rss_first = rec.rss_kb;
        }
        self.last_ts = rec.ts_ms;
        self.rss_last = rec.rss_kb;
        self.samples += 1;
        // Same rule as `Recorder::peak_rate`: a delta needs a strictly
        // later sample and a non-decreasing counter, so a backwards clock
        // or a counter reset never becomes a rate.
        if let Some(prev_ts) = self.prev_ts
            && rec.ts_ms > prev_ts
            && rec.cpu_ticks >= self.prev_cpu
        {
            let cand = (rec.cpu_ticks - self.prev_cpu, (rec.ts_ms - prev_ts) as u64);
            if self.best.is_none_or(|(bd, _)| cand.0 > bd) {
                self.best = Some(cand);
            }
        }
        self.prev_ts = Some(rec.ts_ms);
        self.prev_cpu = rec.cpu_ticks;
    }

    fn into_summary(self, boot_id: String, pid: u32, start_ticks: u64) -> IdentitySummary {
        IdentitySummary {
            boot_id,
            pid,
            start_ticks,
            comm: self.comm,
            workload: self.workload,
            first_ts_ms: self.first_ts,
            last_ts_ms: self.last_ts,
            samples: self.samples,
            peak_delta_ticks: self.best.map(|(d, _)| d),
            peak_elapsed_ms: self.best.map(|(_, e)| e),
            rss_kb_first: self.rss_first,
            rss_kb_last: self.rss_last,
        }
    }
}

/// Build the reply for one observation file. Blocking file I/O over at most
/// 16 MiB: the WebSocket handler runs it on the blocking pool so the
/// metrics path is never stalled.
pub fn read_reply(path: &Path, recording: bool, agent_version: &str) -> ObservationsReply {
    let mut acc: HashMap<(String, u32, u64), IdentityAcc> = HashMap::new();
    let mut order: Vec<(String, u32, u64)> = Vec::new();
    let mut tail: VecDeque<Record> = VecDeque::with_capacity(MAX_REPLY_RECORDS.min(1024) + 1);
    let mut stamps: Vec<i64> = Vec::new();
    let mut total = 0u64;
    let mut unreadable = 0u64;

    for line in record_lines(path) {
        let Ok(line) = line else {
            unreadable += 1;
            continue;
        };
        if line.trim().is_empty() {
            continue;
        }
        let Ok(rec) = serde_json::from_str::<Record>(&line) else {
            unreadable += 1;
            continue;
        };
        total += 1;
        stamps.push(rec.ts_ms);
        let key = (rec.boot_id.clone(), rec.pid, rec.start_ticks);
        match acc.entry(key.clone()) {
            std::collections::hash_map::Entry::Occupied(mut e) => {
                e.get_mut().push(&rec);
            }
            std::collections::hash_map::Entry::Vacant(e) => {
                order.push(key);
                e.insert(IdentityAcc::default()).push(&rec);
            }
        }
        if tail.len() == MAX_REPLY_RECORDS {
            tail.pop_front();
        }
        tail.push_back(rec);
    }

    stamps.sort_unstable();
    stamps.dedup();
    let gaps = stamps
        .windows(2)
        .filter(|w| w[1] - w[0] > 2000)
        .map(|w| [w[0], w[1]])
        .collect();

    let mut identities: Vec<IdentitySummary> = order
        .into_iter()
        .filter_map(|key| {
            let (boot_id, pid, start) = key.clone();
            acc.remove(&key)
                .map(|a| a.into_summary(boot_id, pid, start))
        })
        .collect();
    // Strongest peak first, ties broken deterministically (pid, then start
    // ticks) so equal peaks never reorder between two reads of one file.
    identities.sort_by(|a, b| {
        b.peak_delta_ticks
            .unwrap_or(0)
            .cmp(&a.peak_delta_ticks.unwrap_or(0))
            .then(a.pid.cmp(&b.pid))
            .then(a.start_ticks.cmp(&b.start_ticks))
            .then(a.boot_id.cmp(&b.boot_id))
    });

    ObservationsReply {
        schema: SCHEMA.to_string(),
        agent_version: agent_version.to_string(),
        recording: if recording { "on" } else { "off" }.to_string(),
        boot_id: recorder::boot_id(),
        bounds: Bounds {
            max_span_ms: recorder::MAX_SPAN_MS,
            max_bytes: recorder::MAX_BYTES as u64,
        },
        coverage: Coverage {
            first_ts_ms: stamps.first().copied(),
            last_ts_ms: stamps.last().copied(),
            ticks: stamps.len() as u64,
            gaps,
        },
        identities,
        records: tail.into_iter().collect(),
        records_total: total,
        records_truncated: total > MAX_REPLY_RECORDS as u64,
        records_unreadable: unreadable,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(pid: u32, start: u64, comm: &str, cpu: u64) -> SampleRow {
        SampleRow {
            pid,
            start_ticks: start,
            comm: comm.to_string(),
            workload: "host".to_string(),
            cpu_ticks: cpu,
            rss_kb: 2048,
        }
    }

    fn dir() -> tempfile::TempDir {
        tempfile::tempdir().unwrap()
    }

    /// The switch is off unless it says otherwise, and a typo is off rather
    /// than a host that silently started recording.
    #[test]
    fn the_switch_is_off_unless_explicitly_truthy() {
        for v in [
            None,
            Some(""),
            Some("0"),
            Some("false"),
            Some("no"),
            Some("off"),
            Some(" OFF "),
            Some("nonsense"),
            Some("2"),
        ] {
            assert!(!enabled(v), "{v:?} must keep recording off");
        }
        for v in ["1", "true", "TRUE", " yes ", "on", "On"] {
            assert!(enabled(Some(v)), "{v:?} must turn recording on");
        }
    }

    /// Recording off: no thread, no file, no task. This is the "zero cost on
    /// the sampling path" claim, asserted rather than asserted-in-prose.
    #[test]
    fn recording_off_starts_nothing_and_writes_no_file() {
        let d = dir();
        assert!(
            spawn(d.path(), false).is_none(),
            "off must not start a task"
        );
        assert!(
            !path_in(d.path()).exists(),
            "off must not create an observation file"
        );
        assert!(
            std::fs::read_dir(d.path()).unwrap().next().is_none(),
            "off must not create anything in the state directory"
        );
    }

    /// Recording on: a background task that writes the file within a tick or
    /// two, and stops cleanly (leaving the file synced).
    #[cfg(target_os = "linux")]
    #[test]
    fn a_running_task_writes_the_file_and_stops_cleanly() {
        let d = dir();
        let task = spawn(d.path(), true).expect("on must start a task");
        let path = path_in(d.path());
        let deadline = Instant::now() + Duration::from_secs(10);
        while !path.exists() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(path.exists(), "the task must create the observation file");
        task.stop();
    }

    /// The file holds exactly the eight proven fields and nothing else, and
    /// it is not group/world readable.
    #[test]
    fn the_file_holds_exactly_the_record_fields_and_is_private() {
        let d = dir();
        let path = path_in(d.path());
        let mut rec = ServerRecorder::new(&path).unwrap();
        rec.record_rows(1_000, &[row(7, 111, "burner", 100), row(8, 222, "peer", 5)])
            .unwrap();
        rec.record_rows(2_000, &[row(7, 111, "burner", 300)])
            .unwrap();
        rec.finish().unwrap();

        let text = std::fs::read_to_string(&path).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 3, "one line per active process per tick");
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
        for line in &lines {
            let v: serde_json::Value = serde_json::from_str(line).unwrap();
            let keys: std::collections::BTreeSet<&str> =
                v.as_object().unwrap().keys().map(String::as_str).collect();
            assert_eq!(keys, want, "record fields drifted: {line}");
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "observations must not be group/world readable");
        }
    }

    /// At the rates #94 measured, the 1 h span cap is the bound that binds —
    /// the byte cap is hours away. Pinned here so a future "the byte cap
    /// binds first" comment cannot come back without a measurement.
    #[test]
    fn the_span_cap_binds_before_the_byte_cap_at_measured_rates() {
        let mut r = Recorder::new("boot".into());
        // 7 active identities per tick at ~188 B/record, 1 Hz, two hours.
        let mut ts = 0i64;
        for _ in 0..7200 {
            let rows: Vec<SampleRow> = (0..7)
                .map(|i| row(1000 + i, i as u64 + 1, "worker", ts as u64))
                .collect();
            r.append_rows(ts, &rows);
            ts += 1000;
        }
        let (first, last, _) = r.coverage();
        let span = last.unwrap() - first.unwrap();
        assert!(
            span <= recorder::MAX_SPAN_MS,
            "span cap must hold: {span} ms retained"
        );
        assert!(
            r.bytes() < recorder::MAX_BYTES,
            "at measured rates the byte cap must not bind: {} bytes",
            r.bytes()
        );
        // The oldest hour is gone, not merely hidden.
        assert!(first.unwrap() >= ts - recorder::MAX_SPAN_MS - 1000);
    }

    /// Eviction reaches the file: after the span cap binds, a finished
    /// recording holds no line the ring no longer has.
    #[test]
    fn eviction_leaves_no_stale_line_in_the_file() {
        let d = dir();
        let path = path_in(d.path());
        let mut rec = ServerRecorder::new(&path).unwrap();
        // A coarse clock (4 minutes per tick) drives 40 ticks past the 1 h
        // span cap without spending an hour doing it.
        let mut ts = 0i64;
        for _ in 0..40 {
            rec.record_rows(
                ts,
                &[
                    row(1, 1, "a", ts as u64),
                    row(2, 2, "b", ts as u64),
                    row(3, 3, "c", ts as u64),
                ],
            )
            .unwrap();
            // 4 minutes per tick: 40 ticks span 156 minutes, past the 1 h cap.
            ts += 240_000;
        }
        rec.finish().unwrap();
        let on_disk: Vec<Record> = std::fs::read_to_string(&path)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(on_disk.len(), rec.len(), "file must match the ring");
        let (first, last, _) = {
            let mut stamps: Vec<i64> = on_disk.iter().map(|r| r.ts_ms).collect();
            stamps.sort_unstable();
            (stamps[0], stamps[stamps.len() - 1], ())
        };
        assert!(
            last - first <= recorder::MAX_SPAN_MS,
            "the file must not outlive the span cap: {}..{}",
            first,
            last
        );
        assert!(first > 0, "the oldest ticks must have been evicted");
    }

    /// A deleted file is a deletion, not an invitation to rewrite history.
    #[test]
    fn a_deleted_file_is_not_rewritten_from_the_ring() {
        let d = dir();
        let path = path_in(d.path());
        let mut rec = ServerRecorder::new(&path).unwrap();
        rec.record_rows(1_000, &[row(7, 111, "old", 100)]).unwrap();
        assert!(path.exists());

        assert!(clear(d.path()).unwrap(), "the file was there to delete");
        assert!(!path.exists());

        rec.record_rows(2_000, &[row(9, 222, "new", 10)]).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("new"), "new records are kept: {text}");
        assert!(
            !text.contains("old"),
            "a deleted record must not come back from the ring: {text}"
        );
        assert_eq!(rec.len(), 1, "the ring restarted with the deletion");
    }

    /// Clearing twice is not an error, and clearing a host that never
    /// recorded reports "nothing to delete".
    #[test]
    fn clear_is_idempotent_and_reports_an_absent_file() {
        let d = dir();
        assert!(!clear(d.path()).unwrap(), "nothing to delete");
        std::fs::write(path_in(d.path()), "x\n").unwrap();
        assert!(clear(d.path()).unwrap());
        assert!(!clear(d.path()).unwrap(), "second clear is a no-op");
    }

    /// A restart keeps the bounded history the file already holds.
    #[test]
    fn a_restart_restores_the_file_into_the_ring() {
        let d = dir();
        let path = path_in(d.path());
        {
            let mut rec = ServerRecorder::new(&path).unwrap();
            rec.record_rows(1_000, &[row(7, 111, "burner", 100)])
                .unwrap();
            rec.record_rows(2_000, &[row(7, 111, "burner", 400)])
                .unwrap();
            rec.finish().unwrap();
        }
        let mut restarted = ServerRecorder::new(&path).unwrap();
        assert_eq!(restarted.len(), 2, "the restart must not start blind");
        // The next flush appends; it must not duplicate the restored lines.
        restarted
            .record_rows(3_000, &[row(7, 111, "burner", 500)])
            .unwrap();
        restarted.finish().unwrap();
        let lines = std::fs::read_to_string(&path).unwrap().lines().count();
        assert_eq!(lines, 3, "restored lines must not be written twice");
    }

    /// Two incarnations of one pid stay two identities, and no rate is ever
    /// measured across them (the #94 forced-reuse case, through the reply).
    #[test]
    fn the_reply_never_merges_two_incarnations_of_one_pid() {
        let d = dir();
        let path = path_in(d.path());
        let mut rec = ServerRecorder::new(&path).unwrap();
        // incarnation A: pid 4000, start 10901089, 100 ticks/s
        for (i, cpu) in [199u64, 299, 399, 499].into_iter().enumerate() {
            rec.record_rows(
                1_000 + i as i64 * 1000,
                &[row(4000, 10_901_089, "reuseA", cpu)],
            )
            .unwrap();
        }
        // incarnation B: same pid, new start time, 400 ticks/s
        for (i, cpu) in [782u64, 1182, 1582, 1982].into_iter().enumerate() {
            rec.record_rows(
                6_000 + i as i64 * 1000,
                &[row(4000, 10_901_693, "reuseB", cpu)],
            )
            .unwrap();
        }
        rec.finish().unwrap();

        let reply = read_reply(&path, true, "0.0.0-test");
        assert_eq!(reply.identities.len(), 2, "one pid, two identities");
        let a = reply
            .identities
            .iter()
            .find(|i| i.start_ticks == 10_901_089)
            .unwrap();
        let b = reply
            .identities
            .iter()
            .find(|i| i.start_ticks == 10_901_693)
            .unwrap();
        assert_eq!(a.comm, "reuseA");
        assert_eq!(b.comm, "reuseB");
        assert_eq!(a.samples, 4);
        assert_eq!(b.samples, 4);
        assert_eq!(a.peak_delta_ticks, Some(100), "A's own peak");
        assert_eq!(b.peak_delta_ticks, Some(400), "B's own peak");
        // The pair a pid-keyed reader would fabricate (A's 499 against B's
        // 782) must not appear in either identity.
        for id in [&a, &b] {
            assert_ne!(id.peak_delta_ticks, Some(283), "cross-incarnation delta");
        }
    }

    /// Status, bounds and gaps are reported, and an off host with no file
    /// answers honestly instead of staying silent.
    #[test]
    fn the_reply_reports_status_bounds_and_gaps() {
        let d = dir();
        let path = path_in(d.path());
        let off = read_reply(&path, false, "0.0.0-test");
        assert_eq!(off.schema, SCHEMA);
        assert_eq!(off.recording, "off");
        assert!(off.records.is_empty() && off.identities.is_empty());
        assert_eq!(off.coverage.first_ts_ms, None);
        assert_eq!(off.bounds.max_span_ms, recorder::MAX_SPAN_MS);
        assert_eq!(off.bounds.max_bytes, recorder::MAX_BYTES as u64);

        let mut rec = ServerRecorder::new(&path).unwrap();
        for ts in [0i64, 1_000, 2_000, 9_000] {
            rec.record_rows(ts, &[row(7, 111, "burner", ts as u64)])
                .unwrap();
        }
        rec.finish().unwrap();
        let on = read_reply(&path, true, "0.0.0-test");
        assert_eq!(on.recording, "on");
        assert_eq!(on.coverage.first_ts_ms, Some(0));
        assert_eq!(on.coverage.last_ts_ms, Some(9_000));
        assert_eq!(on.coverage.ticks, 4);
        assert_eq!(on.coverage.gaps, vec![[2_000, 9_000]]);
        assert_eq!(on.records_total, 4);
        assert!(!on.records_truncated);
        assert_eq!(on.records_unreadable, 0);
    }

    /// An interrupted record is counted, not guessed at, and the readable
    /// lines around it still decode.
    #[test]
    fn an_interrupted_line_is_counted_and_skipped() {
        let d = dir();
        let path = path_in(d.path());
        {
            let mut rec = ServerRecorder::new(&path).unwrap();
            rec.record_rows(1_000, &[row(7, 111, "burner", 100)])
                .unwrap();
            rec.finish().unwrap();
        }
        // A SIGTERM mid-write leaves a partial last line.
        let mut text = std::fs::read_to_string(&path).unwrap();
        text.push_str("{\"ts_ms\":2000,\"boot_id\":\"b\",\"pid\":7,\"start_tic");
        std::fs::write(&path, text).unwrap();

        let reply = read_reply(&path, true, "0.0.0-test");
        assert_eq!(reply.records_total, 1, "the complete line survives");
        assert_eq!(reply.records_unreadable, 1, "the partial line is counted");
    }

    /// The reply's raw records are bounded, and the bound is stated.
    #[test]
    fn the_reply_bounds_the_record_tail_and_says_so() {
        let d = dir();
        let path = path_in(d.path());
        let mut rec = ServerRecorder::new(&path).unwrap();
        for i in 0..(MAX_REPLY_RECORDS + 10) {
            rec.record_rows(i as i64, &[row(7, 111, "burner", i as u64)])
                .unwrap();
        }
        rec.finish().unwrap();
        let reply = read_reply(&path, true, "0.0.0-test");
        assert_eq!(reply.records.len(), MAX_REPLY_RECORDS);
        assert_eq!(reply.records_total, (MAX_REPLY_RECORDS + 10) as u64);
        assert!(reply.records_truncated);
        // The tail is the newest end, in file order.
        assert_eq!(
            reply.records.last().unwrap().ts_ms,
            (MAX_REPLY_RECORDS + 9) as i64
        );
    }

    /// Every field of the reply decodes with nothing but defaults: an older
    /// client must never fail on a newer agent, and vice versa.
    #[test]
    fn the_reply_decodes_from_an_empty_object() {
        let reply: ObservationsReply = serde_json::from_str("{}").unwrap();
        assert_eq!(reply, ObservationsReply::default());
        // And a full reply round-trips.
        let full = read_reply(Path::new("/nonexistent/ebbtop-test"), false, "0.0.0-test");
        let text = serde_json::to_string(&full).unwrap();
        let back: ObservationsReply = serde_json::from_str(&text).unwrap();
        assert_eq!(full, back);
    }

    /// A recorded process contributes its comm and workload and nothing
    /// else: a secret in argv or in the environment never reaches the file.
    #[cfg(target_os = "linux")]
    #[test]
    fn no_argument_or_environment_material_reaches_the_file() {
        const ARG_SECRET: &str = "ebb137-secret-arg-do-not-record-7f3a";
        const ENV_SECRET: &str = "ebb137-secret-env-do-not-record-9c1b";
        let d = dir();
        let path = path_in(d.path());
        let mut child = std::process::Command::new("sh")
            .arg("-c")
            .arg("while :; do :; done")
            .arg("sh")
            .arg(format!("--password={ARG_SECRET}"))
            .env("EBB137_MARKER", ENV_SECRET)
            .spawn()
            .expect("spawn a busy child");
        let pid = child.id();

        let mut rec = ServerRecorder::new(&path).unwrap();
        // Three ticks: the first only primes, so the child must be recorded
        // by the third for this test to mean anything.
        for _ in 0..3 {
            rec.tick(now_ms()).unwrap();
            std::thread::sleep(Duration::from_millis(1100));
        }
        rec.finish().unwrap();
        let _ = child.kill();
        let _ = child.wait();

        let text = std::fs::read_to_string(&path).unwrap();
        assert!(
            text.contains(&format!("\"pid\":{pid}")),
            "the busy child must actually have been recorded: {text}"
        );
        assert!(!text.contains(ARG_SECRET), "argv reached the file");
        assert!(!text.contains(ENV_SECRET), "environment reached the file");
    }
}
