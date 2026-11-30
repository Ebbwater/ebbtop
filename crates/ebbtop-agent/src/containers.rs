//! Read-only container labels for cgroup workloads.
//!
//! Rootless podman keeps one JSON blob per container under
//! `$XDG_DATA_HOME/containers/storage/overlay-containers/<id>/userdata/`.
//! Reading those files is enough to turn `libpod-<id>` into a name and
//! image. No `podman` process is started and no runtime socket is opened.

use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

const MAX_LABELS: usize = 64;

/// One container's human labels. Both fields are host data, painted verbatim.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContainerLabel {
    pub name: String,
    pub image: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ContainerLabels {
    /// Full container id (no `libpod-` prefix) to labels.
    pub labels: HashMap<String, ContainerLabel>,
    pub cached_at: u64,
}

fn storage_dir() -> Option<PathBuf> {
    if let Ok(root) = std::env::var("XDG_DATA_HOME")
        && !root.is_empty()
    {
        return Some(PathBuf::from(root).join("containers/storage/overlay-containers"));
    }
    let home = std::env::var("HOME").ok()?;
    if home.is_empty() {
        return None;
    }
    Some(PathBuf::from(home).join(".local/share/containers/storage/overlay-containers"))
}

fn field<'a>(v: &'a serde_json::Value, keys: &[&str]) -> Option<&'a str> {
    keys.iter()
        .find_map(|k| v.get(*k).and_then(serde_json::Value::as_str))
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

/// Collect labels from the filesystem. Unreadable or malformed files are
/// skipped: a label is a convenience, never a source of truth about a host.
pub fn collect() -> ContainerLabels {
    let cached_at = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    match storage_dir() {
        Some(root) => collect_from(&root, cached_at),
        None => ContainerLabels {
            cached_at,
            ..ContainerLabels::default()
        },
    }
}

fn collect_from(root: &std::path::Path, cached_at: u64) -> ContainerLabels {
    let mut out = ContainerLabels {
        cached_at,
        ..ContainerLabels::default()
    };
    let Ok(entries) = fs::read_dir(root) else {
        return out;
    };
    for entry in entries.flatten() {
        if out.labels.len() >= MAX_LABELS {
            break;
        }
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if !ft.is_dir() {
            continue;
        }
        let id = entry.file_name().to_string_lossy().into_owned();
        if id.len() < 12 || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
            continue;
        }
        let config = entry.path().join("userdata/config.v2.json");
        let Ok(text) = fs::read_to_string(config) else {
            continue;
        };
        let Ok(v) = serde_json::from_str::<serde_json::Value>(&text) else {
            continue;
        };
        let Some(name) = field(&v, &["Name", "name"]) else {
            continue;
        };
        let image = field(&v, &["ImageName", "image", "RootfsImageName"])
            .or_else(|| {
                v.get("Config")
                    .and_then(|c| c.get("Image"))
                    .and_then(serde_json::Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            })
            .unwrap_or_default();
        out.labels.insert(
            id,
            ContainerLabel {
                name: name.to_string(),
                image: image.to_string(),
            },
        );
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_a_rootless_podman_config() {
        let dir = tempfile::tempdir().unwrap();
        let id = "a".repeat(64);
        let ud = dir.path().join(&id).join("userdata");
        fs::create_dir_all(&ud).unwrap();
        fs::write(
            ud.join("config.v2.json"),
            r#"{"Name":"web","ImageName":"docker.io/library/nginx:latest"}"#,
        )
        .unwrap();
        let labels = collect_from(dir.path(), 99);
        assert_eq!(labels.cached_at, 99);
        assert_eq!(
            labels.labels.get(&id),
            Some(&ContainerLabel {
                name: "web".into(),
                image: "docker.io/library/nginx:latest".into(),
            })
        );
    }

    #[test]
    fn malformed_unnamed_and_non_hex_entries_are_skipped() {
        let dir = tempfile::tempdir().unwrap();
        let bad = "b".repeat(64);
        let ud = dir.path().join(&bad).join("userdata");
        fs::create_dir_all(&ud).unwrap();
        fs::write(ud.join("config.v2.json"), "not json").unwrap();

        let unnamed = "c".repeat(64);
        let ud2 = dir.path().join(&unnamed).join("userdata");
        fs::create_dir_all(&ud2).unwrap();
        fs::write(ud2.join("config.v2.json"), r#"{"ImageName":"x"}"#).unwrap();

        let not_hex = "not-a-hex-id";
        let ud3 = dir.path().join(not_hex).join("userdata");
        fs::create_dir_all(&ud3).unwrap();
        fs::write(ud3.join("config.v2.json"), r#"{"Name":"x"}"#).unwrap();

        assert!(collect_from(dir.path(), 1).labels.is_empty());
    }
}
