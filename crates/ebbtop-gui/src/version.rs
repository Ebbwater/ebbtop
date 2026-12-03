//! This build's version, compiled into every build.
//!
//! The updater lives behind the `store` feature gate in `update.rs`; the
//! Store package is sealed and has no updater at all, but About and the
//! support summary still have to report the running version, so the version
//! string cannot live in the update module.
//!
//! Issue 17 adds the agent-side half: a configured host already reports its
//! agent version in every metrics frame, so showing it and comparing it with
//! the client is presentation only. No protocol change, no auto-upgrade.
//!
//! The comparison here is stricter than the client updater's tag compare
//! (`ebbtop_core::update`): the agent version arrives from a host this build
//! does not control, so a string that is not a version must read as unknown
//! rather than as an old release and raise an upgrade notice for a peer whose
//! build cannot be identified at all.

use std::cmp::Ordering;

/// `CARGO_PKG_VERSION` of this build (workspace version).
pub fn current_version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

/// The exact command the notice names. It is a deliberate operator action:
/// the installer stages, probes and can roll the agent back. Nothing in the
/// GUI runs it.
pub const AGENT_UPGRADE_COMMAND: &str = "curl -fsSL https://github.com/Ebbwater/ebbtop/releases/latest/download/ebbtop-install.sh | bash -s -- --update";

/// A dotted version plus an optional pre-release tag.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ParsedVersion {
    nums: Vec<u64>,
    pre: Option<Vec<String>>,
}

/// Parse `[v]MAJOR[.MINOR[.PATCH[.N]]][-PRE][+BUILD]`.
///
/// `None` for anything that is not a version: an empty string, a word such as
/// `dev`, a tag with an empty component (`0..3`), more than four numeric
/// components, or an empty pre-release. Build metadata is dropped because
/// SemVer gives it no precedence.
fn parse_version(s: &str) -> Option<ParsedVersion> {
    let s = s.trim();
    let s = s
        .strip_prefix('v')
        .or_else(|| s.strip_prefix('V'))
        .unwrap_or(s);
    if s.is_empty() {
        return None;
    }
    // Build metadata is parsed only so an empty or malformed one is refused;
    // SemVer gives it no precedence.
    let s = match s.split_once('+') {
        None => s,
        Some((head, build)) => {
            if !ids_are_valid(build) {
                return None;
            }
            head
        }
    };
    let (core, pre) = match s.split_once('-') {
        Some((core, pre)) => (core, Some(pre)),
        None => (s, None),
    };
    if core.is_empty() {
        return None;
    }
    let mut nums = Vec::new();
    for part in core.split('.') {
        if part.is_empty() || part.len() > 18 || !part.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        nums.push(part.parse::<u64>().ok()?);
    }
    if nums.len() > 4 {
        return None;
    }
    let pre = match pre {
        None => None,
        Some(pre) => {
            if pre.is_empty() {
                return None;
            }
            let mut ids = Vec::new();
            for id in pre.split('.') {
                if id.is_empty() || !id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
                    return None;
                }
                ids.push(id.to_string());
            }
            Some(ids)
        }
    };
    Some(ParsedVersion { nums, pre })
}

fn is_numeric_id(id: &str) -> bool {
    id.bytes().all(|b| b.is_ascii_digit())
}

/// Dot-separated SemVer identifiers: non-empty, ASCII alphanumerics or `-`.
fn ids_are_valid(s: &str) -> bool {
    !s.is_empty()
        && s.split('.')
            .all(|id| !id.is_empty() && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'))
}

/// Compare two all-digit identifiers without overflowing a `u64`.
fn cmp_numeric(a: &str, b: &str) -> Ordering {
    let a = a.trim_start_matches('0');
    let b = b.trim_start_matches('0');
    a.len().cmp(&b.len()).then_with(|| a.cmp(b))
}

/// SemVer §11 precedence over pre-release identifiers: numeric identifiers
/// compare numerically and sort below alphanumeric ones, which compare in
/// ASCII order; a list that is a prefix of a longer one sorts lower.
fn cmp_pre(a: &[String], b: &[String]) -> Ordering {
    for (x, y) in a.iter().zip(b) {
        let ord = match (is_numeric_id(x), is_numeric_id(y)) {
            (true, true) => cmp_numeric(x, y),
            (true, false) => Ordering::Less,
            (false, true) => Ordering::Greater,
            (false, false) => x.as_str().cmp(y.as_str()),
        };
        if ord != Ordering::Equal {
            return ord;
        }
    }
    a.len().cmp(&b.len())
}

/// SemVer precedence, with missing trailing components counting as zero so
/// `0.3 == 0.3.0`. `None` when either side is not a version at all.
fn compare_versions(a: &str, b: &str) -> Option<Ordering> {
    let a = parse_version(a)?;
    let b = parse_version(b)?;
    let len = a.nums.len().max(b.nums.len());
    for i in 0..len {
        let x = a.nums.get(i).copied().unwrap_or(0);
        let y = b.nums.get(i).copied().unwrap_or(0);
        match x.cmp(&y) {
            Ordering::Equal => continue,
            ord => return Some(ord),
        }
    }
    Some(match (&a.pre, &b.pre) {
        (None, None) => Ordering::Equal,
        // A release outranks any pre-release of the same numbers.
        (None, Some(_)) => Ordering::Greater,
        (Some(_), None) => Ordering::Less,
        (Some(x), Some(y)) => cmp_pre(x, y),
    })
}

/// Short label used in Settings and the source entry: `v` plus the parsed
/// version, or `None` when the agent reported nothing this build can read.
///
/// A malformed string is treated as unknown, never as an old build: the
/// upgrade notice must not fire on a value this client cannot parse.
pub fn agent_version_label(version: Option<&str>) -> Option<String> {
    let parsed = parse_version(version?)?;
    let core: Vec<String> = parsed.nums.iter().map(u64::to_string).collect();
    Some(match parsed.pre {
        Some(pre) => format!("v{}-{}", core.join("."), pre.join(".")),
        None => format!("v{}", core.join(".")),
    })
}

/// Stable key remembering which agent build the operator dismissed, so the
/// same build never re-raises the notice. Anything unreadable is keyed by its
/// raw trimmed text; it cannot raise the notice anyway.
pub fn agent_version_key(version: &str) -> String {
    agent_version_label(Some(version)).unwrap_or_else(|| version.trim().to_string())
}

/// True when the agent on a configured host is older than this client.
/// Missing, empty and malformed versions are never "behind".
pub fn agent_behind(agent: &str, client: &str) -> bool {
    compare_versions(agent, client) == Some(Ordering::Less)
}

/// Decide whether the dismissible notice should be shown. A host that has
/// not reported a readable version, an up-to-date host, and a version the
/// operator already dismissed all stay quiet.
pub fn should_show_agent_notice(agent: Option<&str>, dismissed: &str, client: &str) -> bool {
    let Some(version) = agent else {
        return false;
    };
    let version = version.trim();
    if version.is_empty() {
        return false;
    }
    // Per-version dismissal, persisted in the config. Session-scoped dismissal
    // would re-raise the notice on every launch for a host the operator has
    // already decided about; keying on the build means a newer, still-older
    // agent does raise a fresh notice. Both sides are normalized, so a config
    // written before the key was normalized (or with a leading `v`) still
    // matches the same build.
    let dismissed = dismissed.trim();
    if !dismissed.is_empty() && agent_version_key(version) == agent_version_key(dismissed) {
        return false;
    }
    agent_behind(version, client)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_compare_flags_only_an_older_agent() {
        assert!(agent_behind("0.2.9", "0.3.3"));
        assert!(agent_behind("0.3.2", "0.3.3"));
        assert!(!agent_behind("0.3.3", "0.3.3"));
        assert!(!agent_behind("0.3.4", "0.3.3"));
        assert!(agent_behind("v0.2.9", "v0.3.3"));
        assert!(!agent_behind("", "0.3.3"));
        // Missing trailing components count as zero, as the updater has
        // always compared release tags.
        assert!(agent_behind("0.3", "0.3.1"));
        assert!(!agent_behind("0.3.0", "0.3"));
    }

    #[test]
    fn malformed_versions_are_never_older() {
        for junk in [
            "dev",
            "garbage",
            "unknown",
            "1.2.x",
            "0..3",
            "0.3.4.5.6",
            "-1.2.3",
            "0.3.4-",
            "0.3.4+",
            "1.0.0-rc..1",
            "   ",
            "vv0.3.4",
            "0.3.4+build 7",
        ] {
            assert!(
                !agent_behind(junk, "0.3.4"),
                "{junk:?} must not read as an older agent"
            );
            assert!(
                agent_version_label(Some(junk)).is_none(),
                "{junk:?} must render as unknown, not as a version"
            );
        }
        // The client side is validated too: a junk client version cannot
        // make a good agent look old.
        assert!(!agent_behind("0.2.9", "dev"));
    }

    #[test]
    fn prerelease_sorts_below_its_release() {
        assert!(agent_behind("0.3.4-rc1", "0.3.4"));
        assert!(!agent_behind("0.3.4", "0.3.4-rc1"));
        assert!(!agent_behind("0.3.4-rc1", "0.3.4-rc1"));
        assert!(agent_behind("0.3.4-alpha", "0.3.4-beta"));
        assert!(agent_behind("0.3.4-alpha.1", "0.3.4-alpha.2"));
        assert!(agent_behind("0.3.4-alpha.2", "0.3.4-alpha.10"));
        // Numeric identifiers sort below alphanumeric ones.
        assert!(agent_behind("0.3.4-1", "0.3.4-alpha"));
        // A list that is a prefix of a longer one is lower.
        assert!(agent_behind("0.3.4-alpha", "0.3.4-alpha.1"));
        // Build metadata carries no precedence.
        assert!(!agent_behind("0.3.4+build.7", "0.3.4"));
        assert!(!agent_behind("0.3.4", "0.3.4+other"));
        assert!(!agent_behind("0.3.5-rc1", "0.3.4"));
    }

    #[test]
    fn notice_is_quiet_when_unknown_equal_newer_or_dismissed() {
        assert!(!should_show_agent_notice(None, "", "0.3.3"));
        assert!(!should_show_agent_notice(Some(""), "", "0.3.3"));
        assert!(!should_show_agent_notice(Some("   "), "", "0.3.3"));
        assert!(!should_show_agent_notice(Some("dev"), "", "0.3.3"));
        assert!(!should_show_agent_notice(Some("0.3.3"), "", "0.3.3"));
        assert!(!should_show_agent_notice(Some("0.3.4"), "", "0.3.3"));
        assert!(!should_show_agent_notice(Some("0.2.9"), "0.2.9", "0.3.3"));
        assert!(should_show_agent_notice(Some("0.2.9"), "", "0.3.3"));
        // A newer agent arriving after a dismissal raises a fresh notice.
        assert!(should_show_agent_notice(Some("0.2.10"), "0.2.9", "0.3.3"));
        // The dismissal key is the normalized label, so a config written
        // before the key was normalized still matches.
        assert!(!should_show_agent_notice(Some("0.2.9"), "v0.2.9", "0.3.3"));
        assert!(!should_show_agent_notice(Some("v0.2.9"), "0.2.9", "0.3.3"));
        assert!(!should_show_agent_notice(Some("0.2.9"), "0.2.9", "0.3.3"));
    }

    #[test]
    fn label_and_command_are_stable() {
        assert_eq!(
            agent_version_label(Some("0.3.3")).as_deref(),
            Some("v0.3.3")
        );
        assert_eq!(
            agent_version_label(Some("v0.3.3")).as_deref(),
            Some("v0.3.3")
        );
        assert_eq!(agent_version_label(Some(" 0.3 ")).as_deref(), Some("v0.3"));
        assert_eq!(
            agent_version_label(Some("0.3.4-rc1")).as_deref(),
            Some("v0.3.4-rc1")
        );
        assert_eq!(
            agent_version_label(Some("0.3.4+build.7")).as_deref(),
            Some("v0.3.4")
        );
        assert_eq!(agent_version_label(None), None);
        assert_eq!(agent_version_label(Some("")), None);
        assert_eq!(agent_version_label(Some("dev")), None);
        assert!(AGENT_UPGRADE_COMMAND.contains("--update"));
        assert!(AGENT_UPGRADE_COMMAND.contains("ebbtop-install.sh"));
    }
}
