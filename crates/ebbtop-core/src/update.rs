//! Hot-updater core logic.
//!
//! Pure, platform-independent pieces of the update check: semver compare
//! (leading `v` stripped, unequal lengths tolerated), `SHA256SUMS`
//! parsing, hex-digest comparison, and the per-platform asset pick
//! (Windows `ebbtop.exe`, macOS `EbbTop.app.zip`). Network, download,
//! apply, and restart live in the GUI crate; this module never touches
//! the running install.

use std::cmp::Ordering;

/// Release asset served for Windows installs.
pub const WINDOWS_ASSET: &str = "ebbtop.exe";
/// Release asset served for macOS installs.
pub const MACOS_ASSET: &str = "EbbTop.app.zip";
/// Release asset carrying the checksums every download verifies against.
pub const SUMS_ASSET: &str = "SHA256SUMS";
/// Agent package for a Linux x86_64 host. The published set has no Linux
/// arm64 package, so that host falls back to the operator's notice.
pub const AGENT_LINUX_X86_64_ASSET: &str = "ebbtop-agent-linux-x86_64.tar.gz";

/// Agent package a client may push to a host, by host platform and
/// architecture, or `None` when 0.5.1 must not push one.
///
/// Only `linux`/`x86_64` is served: the macOS agent is a LaunchAgent with no
/// transient-unit equivalent, so a pushed upgrade is refused there and the
/// client falls back to the notice. `arch` is the additive metrics field
/// (`std::env::consts::ARCH`); an older agent sends none, and the caller then
/// passes no arch at all rather than guessing one — a wrong architecture is a
/// package the host cannot run.
pub fn agent_push_asset(platform: &str, arch: &str) -> Option<&'static str> {
    let linux = platform.trim().eq_ignore_ascii_case("linux");
    let x86_64 = arch.trim() == "x86_64";
    (linux && x86_64).then_some(AGENT_LINUX_X86_64_ASSET)
}

/// One release artifact: filename plus its download URL, out of a
/// `/releases/latest` body's `assets` array.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleaseAsset {
    pub name: String,
    pub url: String,
}

/// Asset list out of a `/releases/latest` body. Empty when the body has
/// no usable `assets` array; entries without string name and
/// `browser_download_url` are skipped.
pub fn parse_release_assets(body: &str) -> Vec<ReleaseAsset> {
    let Ok(v) = serde_json::from_str::<serde_json::Value>(body) else {
        return Vec::new();
    };
    let Some(list) = v.get("assets").and_then(|a| a.as_array()) else {
        return Vec::new();
    };
    list.iter()
        .filter_map(|e| {
            Some(ReleaseAsset {
                name: e.get("name")?.as_str()?.to_string(),
                url: e.get("browser_download_url")?.as_str()?.to_string(),
            })
        })
        .collect()
}

/// Download URL for `asset` in a parsed list. `None` when absent.
pub fn release_asset_url(assets: &[ReleaseAsset], asset: &str) -> Option<String> {
    assets
        .iter()
        .find(|a| a.name == asset)
        .map(|a| a.url.clone())
}

/// One parsed `SHA256SUMS` line: `<hex>  <filename>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sha256Entry {
    pub hash: String,
    pub file: String,
}

pub fn strip_leading_v(s: &str) -> &str {
    s.strip_prefix('v').unwrap_or(s)
}

/// Numeric components of a version string after stripping a leading `v`.
/// Each `.`-separated component contributes its leading ASCII-digit run
/// (`"3-beta"` -> `3`); components without digits contribute `0`, so
/// `"1.2"` parses as `[1, 2]`.
pub fn parse_version(s: &str) -> Vec<u64> {
    strip_leading_v(s.trim())
        .split('.')
        .map(|part| {
            let digits: String = part.chars().take_while(|c| c.is_ascii_digit()).collect();
            digits.parse::<u64>().unwrap_or(0)
        })
        .collect()
}

/// Compare two version strings. Missing trailing components count as
/// zero, so `"1.2" == "1.2.0"` and `"0.2" < "0.2.1"`.
pub fn compare_versions(a: &str, b: &str) -> Ordering {
    let a = parse_version(a);
    let b = parse_version(b);
    let len = a.len().max(b.len());
    for i in 0..len {
        let x = a.get(i).copied().unwrap_or(0);
        let y = b.get(i).copied().unwrap_or(0);
        match x.cmp(&y) {
            Ordering::Equal => continue,
            ord => return ord,
        }
    }
    Ordering::Equal
}

/// True when `latest` names a newer release than `current`.
/// Equal or unparsable-as-newer versions mean "no update".
pub fn is_update_available(current: &str, latest: &str) -> bool {
    compare_versions(current, latest) == Ordering::Less
}

/// Parse `SHA256SUMS` text (both `hash  file` and `hash *file` forms).
/// Blank lines are skipped; malformed lines are skipped.
pub fn parse_sha256sums(text: &str) -> Vec<Sha256Entry> {
    text.lines()
        .filter_map(|line| {
            let line = line.trim();
            if line.is_empty() {
                return None;
            }
            let mut parts = line.split_whitespace();
            let hash = parts.next()?;
            let file = parts.next()?;
            if !hash.chars().all(|c| c.is_ascii_hexdigit()) {
                return None;
            }
            Some(Sha256Entry {
                hash: hash.to_string(),
                file: file.strip_prefix('*').unwrap_or(file).to_string(),
            })
        })
        .collect()
}

/// Expected hex digest for `asset` from `SHA256SUMS` text, matching the
/// filename exactly (after stripping a binary-mode `*` marker).
pub fn find_hash_for_asset(sums_text: &str, asset: &str) -> Option<String> {
    parse_sha256sums(sums_text)
        .into_iter()
        .find(|entry| entry.file == asset)
        .map(|entry| entry.hash)
}

/// Compare an expected hex digest against an actual one, ignoring case
/// and surrounding whitespace.
pub fn hashes_match(expected_hex: &str, actual_hex: &str) -> bool {
    expected_hex.trim().eq_ignore_ascii_case(actual_hex.trim()) && !expected_hex.trim().is_empty()
}

/// Release asset filename for a platform name (`"windows"`, `"macos"` /
/// `"darwin"`). `None` for anything else.
pub fn asset_name_for_platform(platform: &str) -> Option<&'static str> {
    if platform.eq_ignore_ascii_case("windows") {
        Some(WINDOWS_ASSET)
    } else if platform.eq_ignore_ascii_case("macos") || platform.eq_ignore_ascii_case("darwin") {
        Some(MACOS_ASSET)
    } else {
        None
    }
}

/// Release asset filename for this build's platform, or `None` on
/// platforms the updater does not serve.
pub fn asset_name_for_current_platform() -> Option<&'static str> {
    if cfg!(windows) {
        Some(WINDOWS_ASSET)
    } else if cfg!(target_os = "macos") {
        Some(MACOS_ASSET)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn leading_v_is_stripped_before_compare() {
        assert_eq!(strip_leading_v("v0.2.0"), "0.2.0");
        assert_eq!(strip_leading_v("0.2.0"), "0.2.0");
        assert_eq!(compare_versions("v0.2.0", "0.2.0"), Ordering::Equal);
    }

    #[test]
    fn unequal_lengths_missing_parts_are_zero() {
        assert_eq!(compare_versions("1.2", "1.2.0"), Ordering::Equal);
        assert_eq!(compare_versions("0.2", "0.2.1"), Ordering::Less);
        assert_eq!(compare_versions("0.2.1", "0.2"), Ordering::Greater);
    }

    #[test]
    fn update_available_only_when_latest_is_newer() {
        assert!(is_update_available("0.2.0", "v0.3.0"));
        assert!(!is_update_available("0.3.0", "0.3.0"));
        assert!(!is_update_available("v0.3.0", "0.2.0"));
        assert!(!is_update_available("0.2.0", "0.2"));
    }

    #[test]
    fn prerelease_suffix_does_not_beat_release() {
        // Numeric-prefix parsing: "0.3.0-beta" -> [0, 3, 0].
        assert_eq!(parse_version("0.3.0-beta"), vec![0, 3, 0]);
        assert_eq!(compare_versions("0.3.0-beta", "0.3.0"), Ordering::Equal);
    }

    /// Dev-channel stamps (`#132`): `<next-stable>-dev.<counter>` parses to
    /// the base components plus the counter because each `.`-separated part
    /// contributes its leading digit run (`"1-dev"` -> `1`). The counter is
    /// therefore a real trailing component: it orders `dev.N < dev.N+1`, and
    /// any `dev.N` with `N > 0` compares newer than the stable base it was
    /// built toward (`0.5.1-dev.42 > 0.5.1`), while still comparing older
    /// than the next stable. The beta pin above is unaffected: a suffix with
    /// no dotted counter adds no component.
    #[test]
    fn dev_stamp_parses_counter_and_orders_after_its_base() {
        assert_eq!(parse_version("0.5.1-dev.42"), vec![0, 5, 1, 42]);
        assert_eq!(parse_version("v0.5.1-dev.42"), vec![0, 5, 1, 42]);
        // Counter ordering, both directions and equality.
        assert_eq!(
            compare_versions("0.5.1-dev.41", "0.5.1-dev.42"),
            Ordering::Less
        );
        assert_eq!(
            compare_versions("0.5.1-dev.42", "0.5.1-dev.41"),
            Ordering::Greater
        );
        assert_eq!(
            compare_versions("0.5.1-dev.42", "0.5.1-dev.42"),
            Ordering::Equal
        );
        // A dev build is newer than the stable base it targets, so a stable
        // client is offered it and the plain compare never offers the base
        // stable back to the dev build (the `#132` migration offer is a
        // gui-level rule on bases, not this compare).
        assert_eq!(compare_versions("0.5.1-dev.42", "0.5.1"), Ordering::Greater);
        assert!(is_update_available("0.5.1", "0.5.1-dev.42"));
        assert!(!is_update_available("0.5.1-dev.42", "0.5.1"));
        // ...but older than the next stable release.
        assert_eq!(compare_versions("0.5.1-dev.42", "0.5.2"), Ordering::Less);
        assert!(is_update_available("0.5.1-dev.42", "0.5.2"));
        // Counter 0 adds nothing over the base; the dev workflow counter is
        // a workflow run number, which starts at 1, so this is unreachable
        // in practice and pinned only to state the compare honestly.
        assert_eq!(parse_version("0.5.1-dev.0"), vec![0, 5, 1, 0]);
        assert_eq!(compare_versions("0.5.1-dev.0", "0.5.1"), Ordering::Equal);
    }

    #[test]
    fn sha256sums_text_and_binary_forms_parse() {
        let text = "abc123  ebbtop.exe\ndef456 *EbbTop.app.zip\n\n";
        let entries = parse_sha256sums(text);
        assert_eq!(
            entries,
            vec![
                Sha256Entry {
                    hash: "abc123".into(),
                    file: "ebbtop.exe".into()
                },
                Sha256Entry {
                    hash: "def456".into(),
                    file: "EbbTop.app.zip".into()
                },
            ]
        );
    }

    #[test]
    fn malformed_sums_lines_are_skipped() {
        let entries = parse_sha256sums("not-a-hash-line\n\n600d42  ebbtop.exe\n");
        assert_eq!(
            entries,
            vec![Sha256Entry {
                hash: "600d42".into(),
                file: "ebbtop.exe".into()
            }]
        );
    }

    #[test]
    fn hash_lookup_matches_exact_asset_name() {
        let text = "aa11  ebbtop.exe\nbb22  EbbTop.app.zip\n";
        assert_eq!(
            find_hash_for_asset(text, "ebbtop.exe").as_deref(),
            Some("aa11")
        );
        assert_eq!(
            find_hash_for_asset(text, "EbbTop.app.zip").as_deref(),
            Some("bb22")
        );
        assert_eq!(find_hash_for_asset(text, "ebbtop"), None);
    }

    #[test]
    fn hash_compare_ignores_case_and_whitespace() {
        assert!(hashes_match("  AB12cd  ", "ab12CD"));
        assert!(!hashes_match("ab12", "ab13"));
    }

    /// A push picks the agent package by platform *and* architecture: only
    /// linux/x86_64 has a published package in 0.5.1, and anything else — a
    /// macOS host, a Linux arm64 host, an architecture spelled differently —
    /// answers `None` so the caller shows the notice instead of sending a
    /// package the host cannot run.
    #[test]
    fn agent_push_asset_needs_linux_and_x86_64() {
        assert_eq!(
            agent_push_asset("linux", "x86_64"),
            Some(AGENT_LINUX_X86_64_ASSET)
        );
        assert_eq!(
            agent_push_asset("Linux", "x86_64"),
            Some(AGENT_LINUX_X86_64_ASSET)
        );
        // Platform strings the client cannot vouch for, and architectures with
        // no published package.
        for (platform, arch) in [
            ("macos", "aarch64"),
            ("macos", "x86_64"),
            ("darwin", "aarch64"),
            ("windows", "x86_64"),
            ("linux", "aarch64"),
            ("linux", "arm64"),
            ("linux", "i686"),
            ("linux", ""),
            ("", "x86_64"),
            ("linux", "x86_64 "),
        ] {
            if (platform, arch) == ("linux", "x86_64 ") {
                // Surrounding whitespace on the arch is tolerated, not guessed
                // around: it is the same architecture.
                assert_eq!(
                    agent_push_asset(platform, arch),
                    Some(AGENT_LINUX_X86_64_ASSET)
                );
                continue;
            }
            assert_eq!(
                agent_push_asset(platform, arch),
                None,
                "{platform:?}/{arch:?} must not select an agent package"
            );
        }
        // The published name is the one the release pipeline enforces.
        assert_eq!(AGENT_LINUX_X86_64_ASSET, "ebbtop-agent-linux-x86_64.tar.gz");
    }

    #[test]
    fn platform_asset_picks() {
        assert_eq!(asset_name_for_platform("windows"), Some(WINDOWS_ASSET));
        assert_eq!(asset_name_for_platform("Windows"), Some(WINDOWS_ASSET));
        assert_eq!(asset_name_for_platform("macos"), Some(MACOS_ASSET));
        assert_eq!(asset_name_for_platform("darwin"), Some(MACOS_ASSET));
        assert_eq!(asset_name_for_platform("linux"), None);
        assert_eq!(asset_name_for_platform(""), None);
    }

    #[test]
    fn release_assets_parse_names_and_urls() {
        let body = r#"{"tag_name":"v0.3.0","assets":[{"name":"ebbtop.exe","browser_download_url":"https://dl.example/e"},{"name":"SHA256SUMS","browser_download_url":"https://dl.example/s"},{"name":42,"browser_download_url":"x"},{"name":"y"}]}"#;
        let assets = parse_release_assets(body);
        assert_eq!(assets.len(), 2, "skips non-string entries: {assets:?}");
        assert_eq!(
            release_asset_url(&assets, "ebbtop.exe").as_deref(),
            Some("https://dl.example/e")
        );
        assert_eq!(
            release_asset_url(&assets, SUMS_ASSET).as_deref(),
            Some("https://dl.example/s")
        );
        assert_eq!(release_asset_url(&assets, "missing"), None);
    }

    #[test]
    fn release_assets_missing_array_is_empty() {
        assert!(parse_release_assets(r#"{"tag_name":"v0.3.0"}"#).is_empty());
        assert!(parse_release_assets("garbage").is_empty());
    }

    #[test]
    fn current_platform_asset_agrees_with_cfg() {
        if cfg!(windows) {
            assert_eq!(asset_name_for_current_platform(), Some(WINDOWS_ASSET));
        } else if cfg!(target_os = "macos") {
            assert_eq!(asset_name_for_current_platform(), Some(MACOS_ASSET));
        } else {
            assert_eq!(asset_name_for_current_platform(), None);
        }
    }
}
