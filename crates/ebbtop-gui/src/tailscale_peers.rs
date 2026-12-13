//! Tailscale peers as extra discovery targets, via `tailscale status --json`.
//!
//! The tailnet is the one "directory" a routed discovery can legitimately
//! use: the client machine is already a member, and its CLI already knows
//! every online peer's `100.x` address. This module reads that list
//! read-only, on the scan thread, and hands back IPv4 CGNAT addresses to
//! probe like any typed target. Everything fails silent: no binary, a
//! non-zero exit, a timeout, oversized or unparsable output all yield an
//! empty list and the caller scans exactly as it would without this module.
//! Nothing here logs peer names or addresses.
//!
//! Phase 1 is IPv4 `100.64/10` only: the discovery scan socket is IPv4, so
//! a peer's `fd7a:` ULA address is skipped even though it parses fine.

use std::collections::BTreeMap;
use std::io::Read;
use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use serde::Deserialize;

/// How long `tailscale status` may run before it is killed. A healthy call
/// answers in tens of milliseconds; this bound only guards a wedged daemon.
const STATUS_TIMEOUT: Duration = Duration::from_secs(2);

/// Largest status document read; a tailnet status is a few KB, and anything
/// past this is not the document we asked for.
const MAX_STATUS_BYTES: u64 = 1 << 20;

#[derive(Debug, Default, Deserialize)]
struct StatusJson {
    #[serde(rename = "Peer", default)]
    peers: BTreeMap<String, Node>,
    // Kept so the field is recognised (and deliberately not iterated):
    // probing ourselves is the loopback target's job.
    #[serde(rename = "Self", default)]
    #[allow(dead_code)]
    self_node: Option<Node>,
}

#[derive(Debug, Clone, Default, Deserialize)]
struct Node {
    #[serde(rename = "TailscaleIPs", default)]
    tailscale_ips: Vec<String>,
    #[serde(rename = "Online", default)]
    online: bool,
}

/// Parse `tailscale status --json` output into deduped online-peer IPv4
/// CGNAT (`100.64/10`) addresses, in peer order. Self is excluded, offline
/// peers are excluded, IPv6 and non-CGNAT addresses are skipped (phase 1),
/// and any malformed input yields an empty list.
pub fn parse_tailscale_status(json: &str) -> Vec<Ipv4Addr> {
    let Ok(status) = serde_json::from_str::<StatusJson>(json) else {
        return Vec::new();
    };
    let mut out: Vec<Ipv4Addr> = Vec::new();
    for peer in status.peers.values() {
        if !peer.online {
            continue;
        }
        for raw in &peer.tailscale_ips {
            let Ok(ip) = raw.parse::<Ipv4Addr>() else {
                continue;
            };
            let o = ip.octets();
            if o[0] != 100 || !(64..=127).contains(&o[1]) {
                continue;
            }
            if !out.contains(&ip) {
                out.push(ip);
            }
        }
    }
    out
}

/// Online tailnet peers' IPv4 addresses, or empty when Tailscale is not
/// installed/running/answering. Blocking up to [`STATUS_TIMEOUT`]; callers
/// run this on the scan thread.
pub fn peer_ipv4s(cancel: &AtomicBool) -> Vec<Ipv4Addr> {
    let Some(json) = status_json(cancel) else {
        return Vec::new();
    };
    parse_tailscale_status(&json)
}

fn status_json(cancel: &AtomicBool) -> Option<String> {
    for candidate in tailscale_candidates() {
        // Bare names resolve through PATH at spawn; absolute fallbacks must
        // exist before we spend a spawn on them.
        if candidate.is_absolute() && !candidate.is_file() {
            continue;
        }
        if let Some(out) =
            run_with_timeout(&candidate, &["status", "--json"], STATUS_TIMEOUT, cancel)
        {
            return Some(out);
        }
    }
    None
}

/// Candidate `tailscale` binaries: PATH first, then the well-known install
/// locations a GUI process may not inherit on PATH (the Windows installer
/// puts the CLI beside the service; the macOS app keeps it in the bundle).
fn tailscale_candidates() -> Vec<PathBuf> {
    #[cfg(windows)]
    {
        vec![
            PathBuf::from("tailscale.exe"),
            PathBuf::from(r"C:\Program Files\Tailscale\tailscale.exe"),
        ]
    }
    #[cfg(target_os = "macos")]
    {
        vec![
            PathBuf::from("tailscale"),
            PathBuf::from("/Applications/Tailscale.app/Contents/MacOS/Tailscale"),
            PathBuf::from("/opt/homebrew/bin/tailscale"),
            PathBuf::from("/usr/local/bin/tailscale"),
        ]
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        vec![PathBuf::from("tailscale")]
    }
}

/// Spawn `program args…`, collect stdout (capped), kill it at `timeout` or
/// when `cancel` is set. `None` on spawn failure, non-zero exit, timeout,
/// cancellation, or unreadable output. A reader thread drains stdout so a
/// chatty child can never deadlock against a full pipe while we poll.
fn run_with_timeout(
    program: &Path,
    args: &[&str],
    timeout: Duration,
    cancel: &AtomicBool,
) -> Option<String> {
    let mut cmd = Command::new(program);
    cmd.args(args)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .stdout(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let mut child = cmd.spawn().ok()?;
    let mut stdout = child.stdout.take()?;
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = stdout.by_ref().take(MAX_STATUS_BYTES).read_to_end(&mut buf);
        let _ = tx.send(buf);
    });
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                if !status.success() {
                    return None;
                }
                // The child has exited, so its stdout is at EOF and the
                // reader is finishing; a short grace covers the hand-off.
                let buf = rx.recv_timeout(Duration::from_millis(250)).ok()?;
                return String::from_utf8(buf).ok();
            }
            Ok(None) => {
                if Instant::now() >= deadline || cancel.load(Ordering::Relaxed) {
                    let _ = child.kill();
                    let _ = child.wait();
                    return None;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(_) => return None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIXTURE: &str = r#"{
        "Version": "1.80.0",
        "Self": {"HostName": "laptop", "TailscaleIPs": ["100.64.0.1", "fd7a:115c:a1e0::1"], "Online": true},
        "Peer": {
            "nodekey:aaa": {"HostName": "pi", "DNSName": "pi.tailnet.ts.net.", "TailscaleIPs": ["100.64.0.2", "fd7a:115c:a1e0::2"], "Online": true},
            "nodekey:bbb": {"HostName": "old-server", "TailscaleIPs": ["100.64.0.3"], "Online": false},
            "nodekey:ccc": {"HostName": "v6only", "TailscaleIPs": ["fd7a:115c:a1e0::3"], "Online": true},
            "nodekey:ddd": {"HostName": "pi-dupe", "TailscaleIPs": ["100.64.0.2"], "Online": true},
            "nodekey:eee": {"HostName": "lan-only", "TailscaleIPs": ["192.168.1.9"], "Online": true}
        }
    }"#;

    #[test]
    fn fixture_yields_the_one_online_cgnat_peer() {
        // Self excluded, offline excluded, v6-only contributes nothing,
        // the duplicate 100.64.0.2 collapses, non-CGNAT is skipped.
        assert_eq!(
            parse_tailscale_status(FIXTURE),
            vec!["100.64.0.2".parse::<Ipv4Addr>().unwrap()]
        );
    }

    #[test]
    fn malformed_and_empty_status_yield_no_peers() {
        for bad in [
            "",
            "not json",
            "{}",
            r#"{"Peer": []}"#,
            r#"{"Peer": {"k": null}}"#,
        ] {
            assert!(parse_tailscale_status(bad).is_empty(), "{bad:?}");
        }
    }

    #[test]
    fn absent_binary_is_a_silent_empty() {
        let cancel = AtomicBool::new(false);
        assert!(
            run_with_timeout(
                Path::new("/nonexistent/ebbtop-tailscale-fixture"),
                &["status", "--json"],
                Duration::from_millis(200),
                &cancel,
            )
            .is_none()
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_hung_child_is_killed_at_the_timeout() {
        let cancel = AtomicBool::new(false);
        let started = Instant::now();
        let out = run_with_timeout(
            Path::new("sleep"),
            &["5"],
            Duration::from_millis(150),
            &cancel,
        );
        assert!(out.is_none(), "timeout must yield None, got {out:?}");
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "kill missed the deadline: {:?}",
            started.elapsed()
        );
    }
}
