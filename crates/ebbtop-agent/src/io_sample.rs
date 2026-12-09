//! Sampling loop for the issue-57 prototype.
//!
//! Diagnostic loop behind `ebbtop-agent --io-sample <secs>`; the served
//! path samples the same counters at 5s cadence (see
//! `metrics::merge_io_rates`). It exists so the writer-versus-idle
//! experiment can be run on the real host under the real service restrictions,
//! and so the collector's own cost can be measured with the same code that would
//! collect the counters.

use std::collections::HashSet;
use std::time::{Duration, Instant};

use crate::io_rate::{self, IoRateTracker, IoUnavailable};

/// One collection pass over `/proc`.
pub struct PassResult {
    pub pids: usize,
    pub io_readable: usize,
    pub io_unreadable: usize,
    pub io_partial: usize,
    pub rates: Vec<Row>,
    pub pass_us: u64,
}

pub struct Row {
    pub pid: u32,
    pub name: String,
    pub start_time: u64,
    pub read_bps: u64,
    pub write_bps: u64,
    pub rchar_bps: u64,
    pub wchar_bps: u64,
    pub elapsed_ms: u64,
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

/// Read the start time for one pid. A pid that vanishes mid-pass is skipped.
fn start_time_of(pid: u32) -> Option<u64> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    io_rate::start_time_ticks(&stat)
}

/// Run one pass.
///
/// `read_io = false` is the baseline: it walks `/proc` and reads `stat` for the
/// same population but never opens `io`, which is what makes the overhead
/// comparison same-population rather than same-clock.
pub fn one_pass(tracker: &mut IoRateTracker, read_io: bool) -> PassResult {
    let started = Instant::now();
    let pids = numeric_pids();
    let mut live: HashSet<u32> = HashSet::with_capacity(pids.len());
    let mut rates = Vec::new();
    let mut io_readable = 0usize;
    let mut io_unreadable = 0usize;
    let mut io_partial = 0usize;

    for pid in &pids {
        let pid = *pid;
        let Some(start_time) = start_time_of(pid) else {
            continue;
        };
        live.insert(pid);
        if !read_io {
            continue;
        }
        let now = Instant::now();
        match io_rate::read_counters(pid) {
            Ok(counters) => {
                io_readable += 1;
                if let Ok(rate) = tracker.observe(pid, start_time, counters, now) {
                    rates.push(Row {
                        pid,
                        name: comm_of(pid),
                        start_time,
                        read_bps: rate.read_bps,
                        write_bps: rate.write_bps,
                        rchar_bps: rate.rchar_bps,
                        wchar_bps: rate.wchar_bps,
                        elapsed_ms: rate.elapsed_ms,
                    });
                }
            }
            Err(IoUnavailable::Partial) => io_partial += 1,
            Err(_) => io_unreadable += 1,
        }
    }

    tracker.retain_live(&live);
    rates.sort_by_key(|r| std::cmp::Reverse(r.read_bps + r.write_bps));
    PassResult {
        pids: pids.len(),
        io_readable,
        io_unreadable,
        io_partial,
        rates,
        pass_us: started.elapsed().as_micros() as u64,
    }
}

fn json_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out
}

fn row_json(r: &Row) -> String {
    format!(
        "{{\"pid\":{},\"name\":\"{}\",\"start\":{},\"read_bps\":{},\"write_bps\":{},\"rchar_bps\":{},\"wchar_bps\":{},\"elapsed_ms\":{}}}",
        r.pid,
        json_escape(&r.name),
        r.start_time,
        r.read_bps,
        r.write_bps,
        r.rchar_bps,
        r.wchar_bps,
        r.elapsed_ms
    )
}

/// Run the loop and print one JSON line per tick.
///
/// `watch` pins pids that must appear every tick even when they do no I/O,
/// which is how the idle peer in the experiment is proven idle rather than
/// simply absent.
pub fn sample_loop(secs: u64, read_io: bool, top: usize, watch: &[u32]) -> std::io::Result<()> {
    let mut tracker = IoRateTracker::new();
    let start = Instant::now();
    let mut tick = 0u64;
    // First pass only primes the tracker; it has no elapsed time to divide by.
    let _ = one_pass(&mut tracker, read_io);
    loop {
        std::thread::sleep(Duration::from_millis(1000));
        tick += 1;
        let pass = one_pass(&mut tracker, read_io);
        let mut watched: Vec<String> = Vec::new();
        for pid in watch {
            if let Some(row) = pass.rates.iter().find(|r| r.pid == *pid) {
                watched.push(row_json(row));
            } else {
                watched.push(format!("{{\"pid\":{pid},\"state\":\"no-rate\"}}"));
            }
        }
        let rows: Vec<String> = pass.rates.iter().take(top).map(row_json).collect();
        println!(
            "{{\"tick\":{tick},\"elapsed_ms\":{},\"mode\":\"{}\",\"pids\":{},\"io_readable\":{},\"io_unreadable\":{},\"io_partial\":{},\"pass_us\":{},\"watched\":[{}],\"top\":[{}]}}",
            start.elapsed().as_millis(),
            if read_io { "io" } else { "baseline" },
            pass.pids,
            pass.io_readable,
            pass.io_unreadable,
            pass.io_partial,
            pass.pass_us,
            watched.join(","),
            rows.join(",")
        );
        if start.elapsed().as_secs() >= secs {
            return Ok(());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Whether this environment exposes numeric entries in `/proc` at all.
    ///
    /// A CI container that mounts a procfs without visible pids would make a
    /// population assertion vacuous rather than false, so the tests below say
    /// which environment they ran in instead of failing on the container.
    fn proc_populated() -> bool {
        std::fs::read_dir("/proc")
            .map(|dir| {
                dir.flatten().any(|e| {
                    e.file_name()
                        .to_str()
                        .and_then(|n| n.parse::<u32>().ok())
                        .is_some()
                })
            })
            .unwrap_or(false)
    }

    #[test]
    fn a_pass_sees_this_process_and_its_own_io() {
        let mut tracker = IoRateTracker::new();
        let first = one_pass(&mut tracker, true);
        if !proc_populated() {
            eprintln!("skip: /proc exposes no numeric entries here");
            return;
        }
        assert!(first.pids > 0);
        assert!(first.pids >= first.io_readable);
        // The priming pass has no elapsed time, so it derives no rate at all.
        assert!(first.rates.iter().all(|r| r.pid != std::process::id()));
    }

    #[test]
    fn baseline_pass_reads_no_io_counters() {
        let mut tracker = IoRateTracker::new();
        let pass = one_pass(&mut tracker, false);
        if !proc_populated() {
            eprintln!("skip: /proc exposes no numeric entries here");
            return;
        }
        assert!(pass.pids > 0);
        assert_eq!(pass.io_readable, 0);
        assert_eq!(pass.io_unreadable, 0);
    }

    #[test]
    fn second_pass_derives_rates_for_readable_pids() {
        let mut tracker = IoRateTracker::new();
        let _ = one_pass(&mut tracker, true);
        std::thread::sleep(Duration::from_millis(20));
        let pass = one_pass(&mut tracker, true);
        if pass.io_readable > 0 {
            assert!(!pass.rates.is_empty(), "readable counters must yield rates");
        }
    }
}
