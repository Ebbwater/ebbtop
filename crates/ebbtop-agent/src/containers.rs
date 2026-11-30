//! Read-only container labels for cgroup workloads.
//!
//! EbbTop groups processes by the cgroup boundary that owns them, so a rootless
//! container that does not run in its own unit shows up as `libpod-<id>` and a
//! reader cannot tell which container it is. Turning that id into a name needs
//! one fact the agent does not otherwise have: which container the id belongs
//! to.
//!
//! The source is `podman ps -a --format json`, run read-only by a background
//! task and cached for [`TTL`]. Reading podman's on-disk metadata instead was
//! measured to be the wrong source: on rootless podman 5.7
//! `overlay-containers/<id>/userdata/config.v2.json` (Docker's filename) exists
//! zero times, `userdata/config.json` is the OCI runtime spec and carries
//! neither name nor image, and the names and images live in a sqlite database
//! that would pull a C dependency into the agent. A list call is the supported
//! read of exactly those two fields.
//!
//! Hard constraints this module keeps:
//!
//! * No engine socket is opened and no lifecycle verb is used — `ps -a` lists.
//! * Nothing runs on the sampling path. The call happens only when a client asks
//!   for labels, inside a task with a hard [`EXEC_TIMEOUT`], and the result is
//!   cached for [`TTL`] whether it succeeded or not, so a broken podman cannot
//!   become an error loop.
//! * Only a name, an image and a creation time leave the agent. Container
//!   command lines, environment and labels are dropped at parse time.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

/// How long a label map is served before it is collected again: the issue asks
/// for labels to refresh within 30 s of a container starting or stopping.
pub const TTL: Duration = Duration::from_secs(30);

/// A pathological reply is bounded here; it is not a product limit. A CI host
/// with a hundred short-lived containers in one minute is the reason it is not
/// smaller.
const MAX_LABELS: usize = 512;

/// A `podman ps` that has not answered by then is treated as absent. The
/// measured call against 16 containers on the reference host is ~0.4 s, and
/// the client's own per-reply deadline is 3 s, so this must stay under it.
const EXEC_TIMEOUT: Duration = Duration::from_secs(2);

/// One container's human labels. Host data, painted verbatim, never localized.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContainerLabel {
    pub name: String,
    pub image: String,
    /// Container creation time, unix seconds. 0 when podman did not report it.
    #[serde(default)]
    pub created: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ContainerLabels {
    /// Full container id (no `libpod-` prefix) to labels.
    pub labels: HashMap<String, ContainerLabel>,
    /// When this map was collected, unix seconds.
    pub cached_at: u64,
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

/// A per-user podman storage tree, used only as a cheap "is there anything to
/// name at all" guard, so a host without containers never pays an exec.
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
/// cheaper than forking a binary that is not installed, and it is the only work
/// this module does on a host without podman.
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

/// Whether a collection is worth spawning for: podman installed and a rootless
/// storage tree present.
fn should_exec() -> bool {
    podman_on_path() && storage_dir().is_some_and(|d| d.is_dir())
}

/// Collect labels. Never fails: an absent podman, a nonzero exit, a timeout or
/// a malformed reply all yield an empty map, which the client renders as the
/// existing `libpod-<id>` label.
pub async fn collect() -> ContainerLabels {
    let cached_at = now_secs();
    if !should_exec() {
        return ContainerLabels::empty_at(cached_at);
    }
    match run_ps().await {
        Some(stdout) => parse_ps_json(&stdout, cached_at),
        None => ContainerLabels::empty_at(cached_at),
    }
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
        let pg = &labels.labels
            ["6f9137a1d6be0000000000000000000000000000000000000000000000000000ff"];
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
        // Serializes to a shape the client decodes without special-casing.
        let json = serde_json::to_string(&labels).unwrap();
        assert_eq!(json, r#"{"labels":{},"cached_at":42}"#);
    }

    /// The guard that keeps a host with no rootless containers from ever
    /// forking podman, and a host with no podman from looping on a spawn error.
    #[test]
    fn exec_is_skipped_without_a_storage_tree() {
        let dir = tempfile::tempdir().unwrap();
        let prev = std::env::var_os("XDG_DATA_HOME");
        // SAFETY: this test owns the variable for its own body and restores it.
        unsafe { std::env::set_var("XDG_DATA_HOME", dir.path()) };
        assert!(
            !should_exec(),
            "a host with no containers/storage must not exec podman"
        );
        std::fs::create_dir_all(dir.path().join("containers/storage")).unwrap();
        // With a tree present the answer depends on podman being on PATH, so
        // assert only that the tree is what changed the answer.
        assert_eq!(should_exec(), podman_on_path());
        match prev {
            Some(v) => unsafe { std::env::set_var("XDG_DATA_HOME", v) },
            None => unsafe { std::env::remove_var("XDG_DATA_HOME") },
        }
    }
}
