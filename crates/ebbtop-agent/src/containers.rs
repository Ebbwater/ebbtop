//! Read-only container labels for cgroup workloads.
//!
//! EbbTop groups processes by the cgroup boundary that owns them, so a rootless
//! container that does not run in its own unit shows up as `libpod-<id>` and a
//! reader cannot tell which container it is. Turning that id into a name needs
//! one fact the agent does not otherwise have: which container the id belongs
//! to.
//!
//! # Two sources, because a hardened unit breaks the first one
//!
//! The preferred source is `podman ps -a --format json`: a supported list call
//! that reports exactly a name, an image and a creation time, and opens no
//! engine socket.
//!
//! It fails on any host whose unit carries `ProtectHostname=yes`. The packaged
//! unit no longer sets that directive (dropped 2026-12-05: it also closed
//! per-process I/O, see `deploy/ebbtop-agent.service`), but a host installed
//! before that change still carries it, and an operator may set it back.
//! Measured on the reference host (rootless podman 5.7, systemd *user* manager
//! in a nested namespace):
//!
//! ```text
//! systemd-run --user --wait --pipe -p NoNewPrivileges=yes \
//!   -p MemoryDenyWriteExecute=yes podman ps -a --format json   -> 16 containers
//! + -p RestrictSUIDSGID=yes -p RestrictRealtime=yes             -> 16 containers
//! + -p ProtectHostname=yes                                      -> exit 126:
//!   "cannot re-exec process to join the existing user namespace"
//! ```
//!
//! `ProtectHostname=yes` implies a UTS-namespace restriction; podman's pause
//! process re-execs into its existing user namespace and that restriction
//! blocks the re-exec. `RestrictNamespaces=uts` alone reproduces it, and on a
//! host whose user manager refuses UTS setup (journalled as "UTS namespace
//! setup is prohibited") the restriction is set without the namespace being
//! owned. An agent that only shelled out would report no labels on such a host.
//! A scratch agent under a unit with the real directive set resolves zero of
//! four containers; that is the measurement that forced the second source.
//!
//! The fallback is podman's own storage database,
//! `$XDG_DATA_HOME/containers/storage/db.sql`, opened **read-only**
//! (`mode=ro` plus `PRAGMA query_only`), table `ContainerConfig` (`ID`, `Name`,
//! `JSON`); the `JSON` column carries `rootfsImageName` and `createdTime`
//! beside the name column, so one query answers all three fields. It works
//! under the identical hardening block, and it is complete where a plain file
//! walk is not: on the same host `overlay-containers/volatile-containers.json`
//! listed 5 of 17 containers while the database had 17.
//!
//! Docker's `config.v2.json` under `overlay-containers/*/userdata/` is **not** a
//! source here: it exists zero times on rootless podman 5.7, and the
//! `config.json` that does exist is the OCI runtime spec, which carries neither
//! name nor image.
//!
//! # Hard constraints
//!
//! * No engine socket is opened and no lifecycle verb is used: `ps -a` lists,
//!   and the database is opened read-only.
//! * Nothing runs on the sampling path. A collection happens only when a client
//!   asks for labels, inside a task with a hard [`EXEC_TIMEOUT`], and the result
//!   is cached for [`TTL`] whether it succeeded or not, so a broken runtime
//!   cannot become an error loop.
//! * Only a name, an image and a creation time leave the agent. Container
//!   command lines, environment and labels are dropped at parse time; the
//!   database's `JSON` blob is never forwarded.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

/// How long a label map is served before it is collected again: the issue asks
/// for labels to refresh within 30 s of a container starting or stopping.
pub const TTL: Duration = Duration::from_secs(30);

/// A pathological reply is bounded here; it is not a product limit. A CI host
/// with a hundred short-lived containers in one minute is why it is not smaller.
const MAX_LABELS: usize = 512;

/// A source that has not answered by then is treated as absent. Measured on the
/// reference host: `podman ps` ~0.4 s and the database query under 10 ms. The
/// client's own per-reply deadline is 3 s, so this must stay under it.
const EXEC_TIMEOUT: Duration = Duration::from_secs(2);

/// One container's human labels. Host data, painted verbatim, never localized.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContainerLabel {
    pub name: String,
    pub image: String,
    /// Container creation time, unix seconds. 0 when the source did not report
    /// a parseable one.
    #[serde(default)]
    pub created: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ContainerLabels {
    /// Full container id (no `libpod-` prefix) to labels.
    pub labels: HashMap<String, ContainerLabel>,
    /// When this map was collected, unix seconds.
    pub cached_at: u64,
    /// Which source answered: `"podman"`, `"db"`, or empty when neither could.
    /// Diagnostic only; the client never branches on it.
    #[serde(default)]
    pub source: String,
}

impl ContainerLabels {
    fn empty_at(cached_at: u64) -> Self {
        Self {
            cached_at,
            ..Self::default()
        }
    }
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// A per-user podman storage tree, used as a cheap "is there anything to name
/// at all" guard, so a host that never ran a container does no work.
fn storage_dir() -> Option<PathBuf> {
    if let Ok(root) = std::env::var("XDG_DATA_HOME")
        && !root.is_empty()
    {
        return Some(PathBuf::from(root).join("containers/storage"));
    }
    let home = std::env::var("HOME").ok()?;
    if home.is_empty() {
        return None;
    }
    Some(PathBuf::from(home).join(".local/share/containers/storage"))
}

/// True when an executable `podman` sits on `PATH`. A handful of `stat`s is
/// cheaper than forking a binary that is not installed.
fn podman_on_path() -> bool {
    let Some(path) = std::env::var_os("PATH") else {
        return false;
    };
    std::env::split_paths(&path).any(|dir| is_executable(&dir.join("podman")))
}

#[cfg(unix)]
fn is_executable(p: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(p)
        .map(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        .unwrap_or(false)
}

#[cfg(not(unix))]
fn is_executable(_p: &Path) -> bool {
    false
}

/// Collect labels. Never fails: an absent runtime, a nonzero exit, a timeout, a
/// locked database or a malformed reply all yield an empty map, which the client
/// renders as the existing `libpod-<id>` label.
///
/// Order: the list call, then the storage database. The first non-empty answer
/// wins, and an empty answer falls through: `[]` is the shape of every
/// permission failure, so it cannot be trusted as "this host has no
/// containers".
pub async fn collect() -> ContainerLabels {
    let cached_at = now_secs();
    let Some(dir) = storage_dir().filter(|d| d.is_dir()) else {
        return ContainerLabels::empty_at(cached_at);
    };

    if podman_on_path()
        && let Some(stdout) = run_ps().await
    {
        let mut labels = parse_ps_json(&stdout, cached_at);
        if !labels.labels.is_empty() {
            labels.source = "podman".to_string();
            return labels;
        }
    }

    collect_from_db(&dir.join("db.sql"), cached_at)
        .unwrap_or_else(|| ContainerLabels::empty_at(cached_at))
}

/// One read-only `podman ps -a --format json`, bounded by [`EXEC_TIMEOUT`].
/// stdin is closed, stderr is discarded and nothing is written anywhere.
async fn run_ps() -> Option<String> {
    let fut = tokio::process::Command::new("podman")
        .args(["ps", "-a", "--format", "json"])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        // Do not leak the child past the deadline.
        .kill_on_drop(true)
        .output();
    let out = tokio::time::timeout(EXEC_TIMEOUT, fut).await.ok()?.ok()?;
    if !out.status.success() {
        return None;
    }
    String::from_utf8(out.stdout).ok()
}

/// Read the labels out of podman's storage database, read-only.
///
/// `None` when the database is missing, unreadable, not a podman DB, or has no
/// usable rows. Any error is a missing label, never a failed request.
fn collect_from_db(path: &Path, cached_at: u64) -> Option<ContainerLabels> {
    let rows = crate::containers_db::read(path)?;
    let mut out = ContainerLabels {
        cached_at,
        source: "db".to_string(),
        ..ContainerLabels::default()
    };
    for (id, name, json) in rows {
        if out.labels.len() >= MAX_LABELS {
            break;
        }
        if id.len() < 12 || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
            continue;
        }
        let name = name.trim();
        if name.is_empty() {
            continue;
        }
        let (image, created) = image_and_created(&json);
        out.labels.insert(
            id,
            ContainerLabel {
                name: name.to_string(),
                image,
                created,
            },
        );
    }
    (!out.labels.is_empty()).then_some(out)
}

/// The two fields this module takes from the container's config blob. Every
/// other key — `CreateCommand`, `labels`, image IDs — is dropped here rather
/// than filtered later, so nothing else can be forwarded by accident.
fn image_and_created(json: &str) -> (String, u64) {
    let Ok(v) = serde_json::from_str::<serde_json::Value>(json) else {
        return (String::new(), 0);
    };
    let image = ["rootfsImageName", "RawImageName"]
        .iter()
        .find_map(|k| v.get(*k).and_then(serde_json::Value::as_str))
        .map(str::trim)
        .unwrap_or_default()
        .to_string();
    let created = v
        .get("createdTime")
        .and_then(serde_json::Value::as_str)
        .and_then(parse_rfc3339_secs)
        .unwrap_or(0);
    (image, created)
}

/// Seconds since the epoch from an RFC 3339 timestamp, without a date crate.
/// podman writes one with a numeric offset (`2026-09-27T12:06:26.27-07:00`) and
/// a fractional second. Anything unparseable yields `None`, which becomes
/// `created: 0` and simply drops the date from the hover.
fn parse_rfc3339_secs(s: &str) -> Option<u64> {
    let num = |from: usize, len: usize| -> Option<i64> {
        s.get(from..from.checked_add(len)?)?.parse::<i64>().ok()
    };
    let (y, mo, d) = (num(0, 4)?, num(5, 2)?, num(8, 2)?);
    let (h, mi, sec) = (num(11, 2)?, num(14, 2)?, num(17, 2)?);
    // Field separators must be where the grammar puts them, so a string of
    // digits with no shape cannot parse as a date.
    if s.as_bytes().get(4) != Some(&b'-') || s.as_bytes().get(7) != Some(&b'-') {
        return None;
    }
    if s.as_bytes().get(10) != Some(&b'T') {
        return None;
    }
    // sec == 60 is a leap second; it is accepted and lands one second into the
    // next minute, which is within this field's day-level display precision.
    if !(1..=12).contains(&mo) || !(1..=31).contains(&d) || h > 23 || mi > 59 || sec > 60 {
        return None;
    }

    // Days since the epoch for a civil date: Howard Hinnant's `days_from_civil`,
    // the inverse of `view::created_date`.
    let y_adj = if mo <= 2 { y - 1 } else { y };
    let era = if y_adj >= 0 { y_adj } else { y_adj - 399 } / 400;
    let yoe = y_adj - era * 400; // [0, 399]
    let mp = if mo > 2 { mo - 3 } else { mo + 9 }; // [0, 11]
    let doy = (153 * mp + 2) / 5 + d - 1; // [0, 365]
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy; // [0, 146096]
    let days = era * 146_097 + doe - 719_468;

    // Offset: `Z`, `±hh:mm`, or absent (treated as UTC). Skip the fraction
    // first, which podman writes as `.27383026`.
    let tail = s.get(19..).unwrap_or("");
    let tail = tail.trim_start_matches(|c: char| c == '.' || c.is_ascii_digit());
    let mut offset = 0i64;
    if tail.len() >= 6
        && (tail.starts_with('+') || tail.starts_with('-'))
        && let (Some(oh), Some(om)) = (
            tail.get(1..3).and_then(|v| v.parse::<i64>().ok()),
            tail.get(4..6).and_then(|v| v.parse::<i64>().ok()),
        )
    {
        let sign = if tail.starts_with('-') { -1 } else { 1 };
        offset = sign * (oh * 3600 + om * 60);
    }

    let secs = days * 86_400 + h * 3600 + mi * 60 + sec - offset;
    u64::try_from(secs).ok()
}

/// Parse `podman ps --format json`. Rows without a hex id or a name are
/// skipped: a label is a convenience, never a source of truth about a host.
fn parse_ps_json(text: &str, cached_at: u64) -> ContainerLabels {
    let mut out = ContainerLabels::empty_at(cached_at);
    let Ok(rows) = serde_json::from_str::<serde_json::Value>(text) else {
        return out;
    };
    let Some(rows) = rows.as_array() else {
        return out;
    };
    for row in rows {
        if out.labels.len() >= MAX_LABELS {
            break;
        }
        let Some(id) = row.get("Id").and_then(serde_json::Value::as_str) else {
            continue;
        };
        // A container id is hex. Requiring that keeps a hostile or corrupt
        // reply from injecting an arbitrary string into the map.
        if id.len() < 12 || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
            continue;
        }
        let Some(name) = row
            .get("Names")
            .and_then(serde_json::Value::as_array)
            .and_then(|n| n.first())
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let image = row
            .get("Image")
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .unwrap_or_default();
        let created = row
            .get("Created")
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(0);
        out.labels.insert(
            id.to_string(),
            ContainerLabel {
                name: name.to_string(),
                image: image.to_string(),
                created,
            },
        );
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> &'static str {
        r#"[
          {"Id":"e9e0c9446801b11761114e9580d4b8372e0b31ad4d9b4aa6c48882ee1f7954a2",
           "Names":["davy-ollama"],"Image":"docker.io/ollama/ollama:latest",
           "Created":1790535986,"State":"exited","Command":["serve"]},
          {"Id":"6f9137a1d6be0000000000000000000000000000000000000000000000000000ff",
           "Names":["davy-pg"],"Image":"docker.io/pgvector/pgvector:pg18",
           "Created":1791700000,"State":"running"}
        ]"#
    }

    #[test]
    fn reads_name_image_and_created_from_a_ps_reply() {
        let labels = parse_ps_json(sample(), 99);
        assert_eq!(labels.cached_at, 99);
        assert_eq!(labels.labels.len(), 2);
        let pg =
            &labels.labels["6f9137a1d6be0000000000000000000000000000000000000000000000000000ff"];
        assert_eq!(pg.name, "davy-pg");
        assert_eq!(pg.image, "docker.io/pgvector/pgvector:pg18");
        assert_eq!(pg.created, 1791700000);
    }

    /// Only the three documented fields survive, whatever else podman reports:
    /// no container command line, no environment, no container labels.
    #[test]
    fn nothing_but_name_image_and_created_is_kept() {
        let labels = parse_ps_json(sample(), 1);
        let one = labels.labels.values().next().unwrap();
        let json = serde_json::to_string(one).unwrap();
        assert!(!json.contains("serve"), "argv leaked: {json}");
        assert!(!json.contains("State"), "{json}");
        assert!(!json.contains("Command"), "{json}");
    }

    #[test]
    fn malformed_empty_and_nameless_replies_are_skipped() {
        for text in ["", "not json", "{}", "[1,2,3]", "null"] {
            assert!(parse_ps_json(text, 1).labels.is_empty(), "{text:?}");
        }
        // Right shape, unusable rows: no name, no id, a non-hex id.
        let partial = r#"[
          {"Id":"aaaaaaaaaaaaaaaaaaaa","Names":[],"Image":"x"},
          {"Names":["no-id"],"Image":"x"},
          {"Id":"not-a-hex-id-at-all","Names":["x"],"Image":"y"}
        ]"#;
        assert!(parse_ps_json(partial, 1).labels.is_empty());
    }

    #[test]
    fn a_missing_image_and_created_still_yields_a_name() {
        let text = r#"[{"Id":"bbbbbbbbbbbbbbbbbbbb","Names":["web"]}]"#;
        let labels = parse_ps_json(text, 7);
        let one = &labels.labels["bbbbbbbbbbbbbbbbbbbb"];
        assert_eq!(one.name, "web");
        assert!(one.image.is_empty());
        assert_eq!(one.created, 0);
    }

    #[test]
    fn an_empty_collection_is_a_value_not_an_error() {
        let labels = ContainerLabels::empty_at(42);
        assert_eq!(labels.cached_at, 42);
        assert!(labels.labels.is_empty());
        assert!(labels.source.is_empty());
        // Serializes to a shape the client decodes without special-casing.
        let json = serde_json::to_string(&labels).unwrap();
        assert_eq!(json, r#"{"labels":{},"cached_at":42,"source":""}"#);
    }

    /// The storage-database blob carries a command line and the container's
    /// environment; only the image name may cross the boundary.
    #[test]
    fn the_db_blob_yields_only_an_image_and_a_time() {
        let blob = r#"{"CreateCommand":["podman","run","--name","x"],
            "rootfsImageName":"docker.io/library/nginx:latest",
            "createdTime":"2026-09-27T12:06:26.27383026-07:00",
            "labels":{"secret":"do-not-forward"}}"#;
        let (image, created) = image_and_created(blob);
        assert_eq!(image, "docker.io/library/nginx:latest");
        // 2026-09-27T19:06:26Z, i.e. the written local time plus its -07:00
        // offset. Cross-checked against `podman ps`'s own `Created` for the
        // same container on the reference host, which reported the identical
        // second value.
        assert_eq!(created, 1_790_535_986);
        assert!(!format!("{image}{created}").contains("podman"));
        assert!(!format!("{image}{created}").contains("do-not-forward"));
    }

    #[test]
    fn a_blob_without_an_image_or_time_still_yields_a_name() {
        assert_eq!(image_and_created("{}"), (String::new(), 0));
        assert_eq!(image_and_created("not json"), (String::new(), 0));
        // RawImageName is the second choice when rootfsImageName is absent.
        let (image, _) = image_and_created(r#"{"RawImageName":"docker.io/x:1"}"#);
        assert_eq!(image, "docker.io/x:1");
    }

    #[test]
    fn rfc3339_offsets_are_applied() {
        // The same instant written three ways must land on one second value.
        let utc = parse_rfc3339_secs("2026-09-27T19:06:26Z").unwrap();
        let offset = parse_rfc3339_secs("2026-09-27T12:06:26-07:00").unwrap();
        let offset_frac = parse_rfc3339_secs("2026-09-27T12:06:26.27383026-07:00").unwrap();
        assert_eq!(utc, offset);
        assert_eq!(utc, offset_frac);
        assert_eq!(
            parse_rfc3339_secs("2026-09-27T21:06:26+02:00").unwrap(),
            utc
        );
        // Garbage is a missing label, not a panic or a wrong date.
        for bad in [
            "",
            "x",
            "2026-13-01T00:00:00Z",
            "2026-09-27T25:00:00Z",
            "20260927T120626Z",
        ] {
            assert_eq!(parse_rfc3339_secs(bad), None, "{bad:?}");
        }
    }

    /// A host that never ran a container must not fork podman or open a
    /// database: both sources sit behind the storage-tree guard.
    #[test]
    fn there_is_no_storage_tree_to_collect_from() {
        let dir = tempfile::tempdir().unwrap();
        let prev = std::env::var_os("XDG_DATA_HOME");
        // SAFETY: this test owns the variable for its own body and restores it.
        unsafe { std::env::set_var("XDG_DATA_HOME", dir.path()) };
        let guard = storage_dir().filter(|d| d.is_dir());
        match prev {
            Some(v) => unsafe { std::env::set_var("XDG_DATA_HOME", v) },
            None => unsafe { std::env::remove_var("XDG_DATA_HOME") },
        }
        assert!(guard.is_none(), "no containers/storage => no source at all");
    }

    /// A missing, unreadable or non-podman database is a missing label, never
    /// an error and never a panic.
    #[test]
    fn a_missing_database_yields_no_labels() {
        let dir = tempfile::tempdir().unwrap();
        assert!(collect_from_db(&dir.path().join("db.sql"), 5).is_none());
        let junk = dir.path().join("junk.sql");
        std::fs::write(&junk, b"this is not a database").unwrap();
        assert!(collect_from_db(&junk, 5).is_none());
    }
}
