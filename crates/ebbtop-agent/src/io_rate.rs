//! Per-process I/O rate prototype (issue #57).
//!
//! This module turns `/proc/<pid>/io` counters into per-process rates.
//! The rates are served on process rows at a 5s cadence (see
//! `metrics::merge_io_rates`); `--io-sample` remains the offline
//! diagnostic that prints the same rates without a client. It answers
//! one question: can the agent turn `/proc/<pid>/io` counters into a rate that
//! ranks a busy writer above an idle peer, on a host where the service unit's
//! restrictions decide what the agent may read?
//!
//! Two counter pairs exist and they are not the same measurement:
//!
//! * `read_bytes` / `write_bytes` count bytes that reached (or were submitted
//!   to) the block layer. A read served from page cache does not move them, and
//!   a delayed write is charged to the process that dirtied the page, not to
//!   whatever flushes it later.
//! * `rchar` / `wchar` count bytes a process moved through read/write syscalls,
//!   including cache hits and terminal traffic.
//!
//! Neither is device throughput. A single write to a mirrored or dm-stacked
//! device is charged once here while the device layer counts it once per
//! backing device, and a container's writes are charged to the process that
//! submitted them, not to the container. The prototype reports the block-layer
//! pair and keeps the syscall pair available for comparison.
//!
//! Everything the kernel refuses to show, every first sample, and every counter
//! that moves backwards is `Unavailable`, never zero. A zero rate is a claim
//! that the process did no I/O; an unreadable counter is a claim the agent
//! cannot make.

use std::collections::HashMap;
use std::fs;
use std::time::Instant;

/// Raw counters for one process, as the kernel reports them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IoCounters {
    /// Bytes fetched from the block layer (`read_bytes`).
    pub read_bytes: u64,
    /// Bytes submitted to the block layer (`write_bytes`).
    pub write_bytes: u64,
    /// Bytes read through syscalls, cache included (`rchar`).
    pub rchar: u64,
    /// Bytes written through syscalls, cache included (`wchar`).
    pub wchar: u64,
}

/// Why a rate could not be derived.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IoUnavailable {
    /// The kernel refused the read (EACCES from the io-file check, or ESRCH).
    Unreadable,
    /// The file opened but one of the four counters was missing.
    Partial,
    /// No earlier sample for this identity, so there is no elapsed time.
    FirstSample,
    /// A counter moved backwards; the baseline was replaced.
    CounterReset,
    /// The pid now belongs to a different process (different start time).
    IdentityChanged,
    /// Elapsed time was too short to divide by.
    TooSoon,
}

impl IoUnavailable {
    /// Stable label for output and assertions.
    pub fn label(self) -> &'static str {
        match self {
            IoUnavailable::Unreadable => "unreadable",
            IoUnavailable::Partial => "partial",
            IoUnavailable::FirstSample => "first-sample",
            IoUnavailable::CounterReset => "counter-reset",
            IoUnavailable::IdentityChanged => "identity-changed",
            IoUnavailable::TooSoon => "too-soon",
        }
    }
}

/// A derived rate. Bytes per second over the observed interval.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IoRate {
    pub read_bps: u64,
    pub write_bps: u64,
    pub rchar_bps: u64,
    pub wchar_bps: u64,
    /// Interval the rate was divided by, in milliseconds.
    pub elapsed_ms: u64,
}

impl IoRate {
    /// Block-layer bytes per second, the number a ranking should use.
    pub fn block_bps(&self) -> u64 {
        self.read_bps.saturating_add(self.write_bps)
    }
}

struct Baseline {
    start_time: u64,
    counters: IoCounters,
    at: Instant,
}

/// Tracks counters per process identity.
///
/// Identity is `(pid, start_time)`, so a recycled pid cannot inherit the
/// previous process's baseline and cannot produce a spike from the difference
/// between two unrelated counters.
#[derive(Default)]
pub struct IoRateTracker {
    entries: HashMap<u32, Baseline>,
}

impl IoRateTracker {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Feed one sample and derive a rate where an earlier sample allows it.
    ///
    /// On `FirstSample`, `CounterReset` and `IdentityChanged` the baseline is
    /// (re)written, so the next call for the same identity answers with a rate.
    pub fn observe(
        &mut self,
        pid: u32,
        start_time: u64,
        counters: IoCounters,
        now: Instant,
    ) -> Result<IoRate, IoUnavailable> {
        match self.entries.get(&pid) {
            None => {
                self.entries.insert(
                    pid,
                    Baseline {
                        start_time,
                        counters,
                        at: now,
                    },
                );
                Err(IoUnavailable::FirstSample)
            }
            Some(prev) if prev.start_time != start_time => {
                self.entries.insert(
                    pid,
                    Baseline {
                        start_time,
                        counters,
                        at: now,
                    },
                );
                Err(IoUnavailable::IdentityChanged)
            }
            Some(prev) => {
                let elapsed = now.saturating_duration_since(prev.at);
                let elapsed_ms = elapsed.as_millis() as u64;
                if elapsed_ms == 0 {
                    return Err(IoUnavailable::TooSoon);
                }
                let reset = counters.read_bytes < prev.counters.read_bytes
                    || counters.write_bytes < prev.counters.write_bytes
                    || counters.rchar < prev.counters.rchar
                    || counters.wchar < prev.counters.wchar;
                if reset {
                    self.entries.insert(
                        pid,
                        Baseline {
                            start_time,
                            counters,
                            at: now,
                        },
                    );
                    return Err(IoUnavailable::CounterReset);
                }
                let d_read = counters.read_bytes - prev.counters.read_bytes;
                let d_write = counters.write_bytes - prev.counters.write_bytes;
                let d_rchar = counters.rchar - prev.counters.rchar;
                let d_wchar = counters.wchar - prev.counters.wchar;
                let per_sec = |delta: u64| -> u64 {
                    // delta * 1000 / elapsed_ms, in u128 to stay exact for
                    // counters above 2^44 bytes on a slow interval.
                    let n = (delta as u128) * 1000u128 / (elapsed_ms as u128);
                    n.min(u64::MAX as u128) as u64
                };
                let rate = IoRate {
                    read_bps: per_sec(d_read),
                    write_bps: per_sec(d_write),
                    rchar_bps: per_sec(d_rchar),
                    wchar_bps: per_sec(d_wchar),
                    elapsed_ms,
                };
                self.entries.insert(
                    pid,
                    Baseline {
                        start_time,
                        counters,
                        at: now,
                    },
                );
                Ok(rate)
            }
        }
    }

    /// Drop baselines for pids that are gone, so the map cannot grow without
    /// bound on a host that churns processes.
    pub fn retain_live(&mut self, live: &std::collections::HashSet<u32>) {
        self.entries.retain(|pid, _| live.contains(pid));
    }
}

/// Read the four counters for one pid.
pub fn read_counters(pid: u32) -> Result<IoCounters, IoUnavailable> {
    let raw =
        fs::read_to_string(format!("/proc/{pid}/io")).map_err(|_| IoUnavailable::Unreadable)?;
    parse_io(&raw).ok_or(IoUnavailable::Partial)
}

/// Parse `/proc/<pid>/io`. Returns `None` unless all four counters are present.
pub fn parse_io(raw: &str) -> Option<IoCounters> {
    let mut read_bytes = None;
    let mut write_bytes = None;
    let mut rchar = None;
    let mut wchar = None;
    for line in raw.lines() {
        if let Some(v) = line.strip_prefix("read_bytes:") {
            read_bytes = v.trim().parse::<u64>().ok();
        } else if let Some(v) = line.strip_prefix("write_bytes:") {
            write_bytes = v.trim().parse::<u64>().ok();
        } else if let Some(v) = line.strip_prefix("rchar:") {
            rchar = v.trim().parse::<u64>().ok();
        } else if let Some(v) = line.strip_prefix("wchar:") {
            wchar = v.trim().parse::<u64>().ok();
        }
    }
    Some(IoCounters {
        read_bytes: read_bytes?,
        write_bytes: write_bytes?,
        rchar: rchar?,
        wchar: wchar?,
    })
}

/// Parse a `/proc/<pid>/stat` start time (field 22) in clock ticks.
///
/// Field 2 (`comm`) can contain spaces and parentheses, so the fields are
/// counted after the last `)`, as the rest of the crate does.
pub fn start_time_ticks(stat: &str) -> Option<u64> {
    let rest = stat.rsplit_once(')')?.1;
    // `rest` starts with " S 1 ..." — the state is field 3, so start time
    // (field 22) is the 20th whitespace-separated token here.
    rest.split_whitespace().nth(19)?.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn counters(r: u64, w: u64) -> IoCounters {
        IoCounters {
            read_bytes: r,
            write_bytes: w,
            rchar: r,
            wchar: w,
        }
    }

    #[test]
    fn first_sample_is_unavailable_not_zero() {
        let mut t = IoRateTracker::new();
        let now = Instant::now();
        assert_eq!(
            t.observe(10, 1, counters(500, 500), now),
            Err(IoUnavailable::FirstSample)
        );
    }

    #[test]
    fn second_sample_derives_rate_over_elapsed_time() {
        let mut t = IoRateTracker::new();
        let t0 = Instant::now();
        let _ = t.observe(10, 1, counters(0, 0), t0);
        let rate = t
            .observe(
                10,
                1,
                counters(2_000, 1_000),
                t0 + Duration::from_millis(500),
            )
            .expect("second sample must derive a rate");
        assert_eq!(rate.elapsed_ms, 500);
        assert_eq!(rate.read_bps, 4_000);
        assert_eq!(rate.write_bps, 2_000);
        assert_eq!(rate.block_bps(), 6_000);
    }

    #[test]
    fn counter_reset_is_unavailable_and_rebaselines() {
        let mut t = IoRateTracker::new();
        let t0 = Instant::now();
        let _ = t.observe(10, 1, counters(9_000, 9_000), t0);
        assert_eq!(
            t.observe(10, 1, counters(10, 10), t0 + Duration::from_secs(1)),
            Err(IoUnavailable::CounterReset)
        );
        let rate = t
            .observe(10, 1, counters(1_010, 1_010), t0 + Duration::from_secs(2))
            .expect("rebaselined sample must derive a rate");
        assert_eq!(rate.read_bps, 1_000);
    }

    #[test]
    fn recycled_pid_does_not_inherit_a_baseline() {
        let mut t = IoRateTracker::new();
        let t0 = Instant::now();
        let _ = t.observe(10, 100, counters(0, 0), t0);
        // Same pid, different start time: a different process.
        assert_eq!(
            t.observe(
                10,
                200,
                counters(1 << 40, 1 << 40),
                t0 + Duration::from_secs(1)
            ),
            Err(IoUnavailable::IdentityChanged)
        );
        let rate = t
            .observe(
                10,
                200,
                counters((1 << 40) + 100, 1 << 40),
                t0 + Duration::from_secs(2),
            )
            .expect("new identity derives its own rate");
        assert_eq!(rate.read_bps, 100);
    }

    #[test]
    fn zero_elapsed_time_is_not_a_division_by_zero() {
        let mut t = IoRateTracker::new();
        let t0 = Instant::now();
        let _ = t.observe(10, 1, counters(0, 0), t0);
        assert_eq!(
            t.observe(10, 1, counters(1, 1), t0),
            Err(IoUnavailable::TooSoon)
        );
    }

    #[test]
    fn a_missing_counter_is_partial_not_zero() {
        let raw = "rchar: 10\nwchar: 20\nread_bytes: 30\n";
        assert_eq!(parse_io(raw), None);
    }

    #[test]
    fn all_four_counters_parse() {
        let raw = "rchar: 1\nwchar: 2\nsyscr: 3\nsyscw: 4\nread_bytes: 5\nwrite_bytes: 6\ncancelled_write_bytes: 7\n";
        assert_eq!(
            parse_io(raw),
            Some(IoCounters {
                read_bytes: 5,
                write_bytes: 6,
                rchar: 1,
                wchar: 2
            })
        );
    }

    #[test]
    fn start_time_survives_a_hostile_comm() {
        // comm contains a space and parentheses; field 22 is still the 20th
        // token after the last ')'.
        let stat =
            "4242 (we ird) name) S 1 4242 4242 0 -1 4194560 100 0 0 0 1 2 0 0 20 0 3 0 987654 0 0";
        assert_eq!(start_time_ticks(stat), Some(987_654));
    }

    #[test]
    fn retain_live_drops_dead_pids() {
        let mut t = IoRateTracker::new();
        let t0 = Instant::now();
        let _ = t.observe(1, 1, counters(0, 0), t0);
        let _ = t.observe(2, 2, counters(0, 0), t0);
        let live: std::collections::HashSet<u32> = [2u32].into_iter().collect();
        t.retain_live(&live);
        assert_eq!(t.len(), 1);
    }
}
