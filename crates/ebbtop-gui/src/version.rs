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
///
/// 0.5.1 pins the version the client is aiming at (`--version v0.5.1`) instead
/// of tracking `/latest`: the notice names one target, and an operator who
/// copies the command must land on exactly that release rather than on
/// whatever is newest when the command finally runs.
pub fn agent_upgrade_command(target: &str) -> String {
    let label = agent_version_label(Some(target)).unwrap_or_else(|| target.trim().to_string());
    format!(
        "curl -fsSL https://github.com/Ebbwater/ebbtop/releases/latest/download/ebbtop-install.sh | bash -s -- --update --version {label}"
    )
}

/// What the operator reads when a host stays behind: the agent's own journal,
/// exactly as the installer writes it.
pub const AGENT_UPGRADE_JOURNAL_COMMAND: &str =
    "journalctl --user -u ebbtop-agent.service -n 40 --no-pager";

/// Where the installer's own account is published: the transient upgrade unit
/// the agent starts (`systemd-run --unit=ebbtop-agent-upgrade`). Its last
/// stdout line is the machine-readable `result=` value. That line never
/// reaches the wire, so the "restarted on the previous version" notice points
/// the operator here instead of claiming to know the installer's outcome.
/// Desktop builds only: the Store package has no pushed upgrade to report.
#[cfg(not(feature = "store"))]
pub const INSTALLER_JOURNAL_COMMAND: &str =
    "journalctl --user -u ebbtop-agent-upgrade -n 40 --no-pager";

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

/// True when the agent on a configured host is older than `target` — the
/// release tag the client is aiming at, not this build.
/// Missing, empty and malformed versions are never "behind".
pub fn agent_behind(agent: &str, target: &str) -> bool {
    compare_versions(agent, target) == Some(Ordering::Less)
}

/// First fully-compatible agent for a client release at or past a breaking
/// wire/carrier change, or `None` when no known entry applies (older
/// clients, or a string this build cannot parse at all).
///
/// Pure table, newest threshold last: each row is
/// `(lowest breaking client version, first fully-compatible agent)`.
/// Release checklist: add a row in the same release that introduces a
/// breaking wire/carrier change, naming the first agent release that speaks
/// the new carrier natively.
///
/// The compare is on the numeric core only, so a Dev stamp counts by its
/// base (`0.5.4-dev.3` and `0.5.3-dev.42` both count as `>= 0.5.3`): a Dev
/// build already carries the breaking change its base is heading for.
///
/// This feeds a warning only, never a hard block: the core's legacy-carrier
/// fallback keeps older agents working, a hard block would trap updates
/// for unreachable/unknown hosts forever, and it cannot apply to Store
/// builds at all (they have no updater dialog to block in).
#[allow(dead_code)] // updater is compiled out of Store builds; tested in both
pub fn min_agent_for_client(client_version: &str) -> Option<&'static str> {
    // (breaking client core, first fully-compatible agent). Add an entry
    // here in the same release that introduces a breaking change.
    const TABLE: &[(&[u64], &str)] = &[(&[0, 5, 3], "0.5.3")];
    let parsed = parse_version(client_version)?;
    let mut min_agent = None;
    for (core, agent) in TABLE {
        let len = parsed.nums.len().max(core.len());
        let ord = (0..len)
            .map(|i| {
                parsed
                    .nums
                    .get(i)
                    .copied()
                    .unwrap_or(0)
                    .cmp(&core.get(i).copied().unwrap_or(0))
            })
            .fold(Ordering::Equal, |acc, ord| {
                if acc != Ordering::Equal { acc } else { ord }
            });
        if ord != Ordering::Less {
            min_agent = Some(*agent);
        }
    }
    min_agent
}

/// True when both strings name the same version, tolerating a leading `v`,
/// missing trailing components (`0.3` == `0.3.0`) and build metadata.
pub fn same_version(a: &str, b: &str) -> bool {
    compare_versions(a, b) == Some(Ordering::Equal)
}

/// The stable release domain both ends enforce: exactly two to four numeric
/// components after an optional leading `v`, with no pre-release and no build
/// metadata. A component is one to nine ASCII digits and the whole value is at
/// most 32 bytes, which is the agent's own `normalize_version` limit.
///
/// This is deliberately narrower than [`parse_version`]: an agent in the field
/// may report a pre-release build, and that still renders, but a *target* the
/// client would push or download must be in the domain the release workflow
/// publishes (`.github/workflows/release.yml` serves stable `vX.Y.Z` only).
pub fn stable_components(version: &str) -> Option<Vec<u64>> {
    let s = version.trim();
    let s = s.strip_prefix('v').unwrap_or(s);
    if s.is_empty() || s.len() > 32 {
        return None;
    }
    let mut nums = Vec::new();
    for part in s.split('.') {
        if part.is_empty() || part.len() > 9 || !part.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        nums.push(part.parse::<u64>().ok()?);
    }
    if !(2..=4).contains(&nums.len()) {
        return None;
    }
    Some(nums)
}

/// The normalized `vX.Y.Z` label of a stable-domain target, or `None` when the
/// string is outside that domain (`0.5.1-rc.1`, five components, `1`, `dev`).
pub fn stable_target(version: &str) -> Option<String> {
    let nums = stable_components(version)?;
    Some(format!(
        "v{}",
        nums.iter()
            .map(u64::to_string)
            .collect::<Vec<_>>()
            .join(".")
    ))
}

/// Compare two stable-domain versions, missing components counting as zero.
fn stable_cmp(a: &[u64], b: &[u64]) -> Ordering {
    let len = a.len().max(b.len());
    for i in 0..len {
        let ord = a
            .get(i)
            .copied()
            .unwrap_or(0)
            .cmp(&b.get(i).copied().unwrap_or(0));
        if ord != Ordering::Equal {
            return ord;
        }
    }
    Ordering::Equal
}

/// True when a stable-domain `agent` version is older than a stable-domain
/// `target`. A value outside the domain is never "behind" here; callers that
/// must refuse it use [`stable_target`] first.
pub fn stable_agent_behind(agent: &str, target: &str) -> bool {
    match (stable_components(agent), stable_components(target)) {
        (Some(a), Some(t)) => stable_cmp(&a, &t) == Ordering::Less,
        _ => false,
    }
}

/// Decide whether the dismissible notice should be shown. A host that has
/// not reported a readable version, a host that is at (or ahead of) the
/// release target, and a version the operator already dismissed all stay
/// quiet.
///
/// `target` is the newest release tag the updater fetched, never this build:
/// a client that is itself behind the release must still flag a host whose
/// agent is further behind, and a host already at the target stays quiet even
/// though the client is older than that tag.
pub fn should_show_agent_notice(agent: Option<&str>, dismissed: &str, target: &str) -> bool {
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
    agent_behind(version, target)
}

/// The agent version to act on this frame: the live report when it names
/// anything at all, else the last readable version remembered for the
/// source (`Source::last_agent_version`), else `None`.
///
/// A malformed live value still wins over the remembered one: it preserves
/// the current "a version this build cannot read renders unknown and never
/// counts as old" behaviour, rather than resurrecting a stale remembered
/// build behind a host that is in fact reporting something unreadable.
/// Only an absent or blank live report falls back.
pub fn effective_agent_version<'a>(
    live: Option<&'a str>,
    persisted: Option<&'a str>,
) -> Option<&'a str> {
    if let Some(live) = live.filter(|v| !v.trim().is_empty()) {
        return Some(live);
    }
    persisted.filter(|v| !v.trim().is_empty())
}

/// The version to persist for a source after seeing `live` this frame.
///
/// Only a readable version (one [`agent_version_label`] accepts) replaces
/// the remembered one, trimmed as reported; anything else — absent, blank
/// or malformed — keeps what was remembered. Only readable versions are
/// ever persisted, so a junk live report can neither overwrite a good
/// remembered build nor become one.
pub fn remember_agent_version(persisted: &Option<String>, live: Option<&str>) -> Option<String> {
    match live {
        Some(live) if agent_version_label(Some(live)).is_some() => Some(live.trim().to_string()),
        _ => persisted.clone(),
    }
}

/// Closes the loop the notice opens: remembers the agent build a host was
/// behind on, and reports the one log line that says it caught up.
///
/// The notice itself is derived per frame (`should_show_agent_notice`), so it
/// clears by itself once the host reaches the target. What cannot be derived
/// is the *pair* of versions, and the requirement that the transition is
/// recorded once: a host that stays behind keeps raising the line here, and a
/// dismissal never looks like a catch-up because this watch compares versions
/// rather than reading the notice.
#[derive(Debug, Default)]
pub struct NoticeWatch {
    /// (agent version seen while behind, target it was behind on).
    behind: Option<(String, String)>,
}

impl NoticeWatch {
    /// Feed one metrics frame. Returns the log line exactly once, on the
    /// frame a host that was behind is first seen at or past its target.
    pub fn observe(&mut self, agent: Option<&str>, target: &str) -> Option<String> {
        let agent = agent.map(str::trim).filter(|a| !a.is_empty());
        let target = target.trim();
        let Some(agent) = agent else {
            // An unreadable or absent version says nothing about progress.
            return None;
        };
        // A version this build cannot read is never "the target": it must not
        // close the loop for a host that is still behind.
        agent_version_label(Some(agent))?;
        if agent_behind(agent, target) {
            self.behind = Some((agent.to_string(), target.to_string()));
            return None;
        }
        let (from, _) = self.behind.take()?;
        Some(format!("agent {from} -> {agent}"))
    }

    /// The build this watch is still waiting on, for tests and diagnostics.
    #[cfg(test)]
    pub fn waiting_on(&self) -> Option<&str> {
        self.behind.as_ref().map(|(from, _)| from.as_str())
    }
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
    fn min_agent_table_covers_the_known_breaking_release() {
        assert_eq!(min_agent_for_client("0.5.2"), None);
        assert_eq!(min_agent_for_client("v0.5.2"), None);
        assert_eq!(min_agent_for_client("0.5.3"), Some("0.5.3"));
        assert_eq!(min_agent_for_client("v0.5.3"), Some("0.5.3"));
        assert_eq!(min_agent_for_client("0.6.0"), Some("0.5.3"));
        // Dev stamps count by their base, whichever side of the release.
        assert_eq!(min_agent_for_client("0.5.4-dev.3"), Some("0.5.3"));
        assert_eq!(min_agent_for_client("0.5.3-dev.42"), Some("0.5.3"));
        assert_eq!(min_agent_for_client("0.5.2-dev.42"), None);
        // Junk and older shapes are unknown, never a guessed minimum.
        for junk in ["", "dev", "garbage", "0.5.x", "0..3", "  "] {
            assert_eq!(min_agent_for_client(junk), None, "{junk:?}");
        }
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
        assert!(!should_show_agent_notice(None, "", "0.5.1"));
        assert!(!should_show_agent_notice(Some(""), "", "0.5.1"));
        assert!(!should_show_agent_notice(Some("   "), "", "0.5.1"));
        assert!(!should_show_agent_notice(Some("dev"), "", "0.5.1"));
        assert!(!should_show_agent_notice(Some("0.5.1"), "", "0.5.1"));
        assert!(!should_show_agent_notice(Some("0.5.2"), "", "0.5.1"));
        assert!(!should_show_agent_notice(Some("0.4.4"), "0.4.4", "0.5.1"));
        assert!(should_show_agent_notice(Some("0.4.4"), "", "0.5.1"));
        // A newer agent arriving after a dismissal raises a fresh notice.
        assert!(should_show_agent_notice(Some("0.4.5"), "0.4.4", "0.5.1"));
        // The dismissal key is the normalized label, so a config written
        // before the key was normalized still matches.
        assert!(!should_show_agent_notice(Some("0.4.4"), "v0.4.4", "0.5.1"));
        assert!(!should_show_agent_notice(Some("v0.4.4"), "0.4.4", "0.5.1"));
        assert!(!should_show_agent_notice(Some("0.4.4"), "0.4.4", "0.5.1"));
    }

    /// Safeguard #2: a DOWN host reports no live version after a restart, so
    /// the remembered build is the effective one — but a malformed live
    /// report still wins (unknown, never old), and only readable live
    /// versions are ever remembered.
    #[test]
    fn the_effective_version_falls_back_to_the_remembered_one() {
        // Live wins over persisted, readable or not.
        assert_eq!(
            effective_agent_version(Some("0.5.1"), Some("0.4.4")),
            Some("0.5.1")
        );
        assert_eq!(
            effective_agent_version(Some("dev"), Some("0.4.4")),
            Some("dev")
        );
        assert!(!should_show_agent_notice(
            effective_agent_version(Some("dev"), Some("0.4.4")),
            "",
            "0.5.1"
        ));
        // Absent or blank live falls back to the remembered build, which
        // then drives the notice exactly as a live report would.
        for live in [None, Some(""), Some("   ")] {
            assert_eq!(
                effective_agent_version(live, Some("0.4.4")),
                Some("0.4.4"),
                "{live:?} must fall back to the remembered version"
            );
            assert!(should_show_agent_notice(
                effective_agent_version(live, Some("0.4.4")),
                "",
                "0.5.1"
            ));
        }
        // Nothing remembered and nothing live: still unknown.
        assert_eq!(effective_agent_version(None, None), None);
        assert_eq!(effective_agent_version(Some(""), Some("")), None);
        assert_eq!(effective_agent_version(None, Some("  ")), None);

        // Remembering: a readable live version replaces the remembered
        // one (trimmed); anything else keeps it and never persists junk.
        let persisted = Some("0.4.4".to_string());
        assert_eq!(
            remember_agent_version(&persisted, Some("0.5.1")),
            Some("0.5.1".to_string())
        );
        assert_eq!(
            remember_agent_version(&persisted, Some(" 0.5.1 ")),
            Some("0.5.1".to_string())
        );
        assert_eq!(
            remember_agent_version(&persisted, Some("v0.5.1")),
            Some("v0.5.1".to_string())
        );
        for live in [None, Some(""), Some("   "), Some("dev"), Some("0..3")] {
            assert_eq!(
                remember_agent_version(&persisted, live),
                persisted,
                "{live:?} must not overwrite the remembered version"
            );
        }
        // With nothing remembered, only a readable live version creates one.
        assert_eq!(remember_agent_version(&None, Some("dev")), None);
        assert_eq!(remember_agent_version(&None, None), None);
        assert_eq!(
            remember_agent_version(&None, Some("0.4.4")),
            Some("0.4.4".to_string())
        );
    }

    /// The notice compares the agent with the release *target*, not with this
    /// build. Both directions matter: a stale client must still flag a stale
    /// host, and a host at the target must stay quiet even though the client
    /// is older than that tag.
    #[test]
    fn the_notice_compares_the_agent_with_the_release_target() {
        // The client is 0.4.0; the newest release is 0.5.1; the host is 0.4.4.
        // Against the client the host would look *current* (0.4.4 > 0.4.0) and
        // the notice would stay silent; against the target it is behind.
        assert!(!agent_behind("0.4.4", "0.4.0"));
        assert!(should_show_agent_notice(Some("0.4.4"), "", "v0.5.1"));

        // The other way: the host already runs the newest release while the
        // client is older than it. Nothing to do on the host, so quiet.
        assert!(!should_show_agent_notice(Some("0.5.1"), "", "v0.5.1"));
        assert!(!should_show_agent_notice(Some("0.5.1"), "", "0.5.1"));
        assert!(!should_show_agent_notice(
            Some("v0.5.1+build.9"),
            "",
            "0.5.1"
        ));

        // A host ahead of the target (a pre-release of the next tag, or a
        // build the release API has not published yet) is quiet too.
        assert!(!should_show_agent_notice(Some("0.6.0"), "", "0.5.1"));
        // Missing and malformed values stay unknown whatever the target is.
        assert!(!should_show_agent_notice(None, "", "0.5.1"));
        assert!(!should_show_agent_notice(Some("dev"), "", "0.5.1"));
        assert!(!should_show_agent_notice(
            Some("0.4.4"),
            "",
            "not-a-version"
        ));

        assert!(same_version("v0.5.1", "0.5.1"));
        assert!(same_version("0.5.1+build.7", "0.5.1"));
        assert!(!same_version("0.5.1", "0.5.2"));
        assert!(!same_version("dev", "dev"));
    }

    /// The notice's command carries the target, so a copy lands on the release
    /// the notice names rather than on whatever `/latest` has become.
    #[test]
    fn the_pinned_command_carries_the_target_version() {
        let cmd = agent_upgrade_command("v0.5.1");
        assert!(cmd.contains("--update"), "not an update: {cmd}");
        assert!(cmd.contains("--version v0.5.1"), "target not pinned: {cmd}");
        assert!(cmd.contains("ebbtop-install.sh"), "no installer: {cmd}");
        assert!(
            cmd.starts_with("curl -fsSL https://github.com/Ebbwater/ebbtop/releases/latest/download/ebbtop-install.sh | bash -s -- "),
            "command shape changed: {cmd}"
        );
        // A tag spelled without the prefix, and with build metadata, pins the
        // same readable version.
        assert_eq!(agent_upgrade_command("0.5.1"), cmd);
        assert!(agent_upgrade_command("v0.5.1+build.7").contains("--version v0.5.1"));
        // The journal command is the agent's own, unpinned.
        assert!(
            AGENT_UPGRADE_JOURNAL_COMMAND.contains("journalctl --user -u ebbtop-agent.service")
        );
        assert!(AGENT_UPGRADE_JOURNAL_COMMAND.ends_with("--no-pager"));
        // The installer's account is the transient unit's journal: the
        // `result=` line is published there and only there.
        #[cfg(not(feature = "store"))]
        assert_eq!(
            INSTALLER_JOURNAL_COMMAND,
            "journalctl --user -u ebbtop-agent-upgrade -n 40 --no-pager"
        );
    }

    /// One log line, once, on the frame a host that was behind reaches the
    /// target; a host that stays behind produces nothing, and a dismissal is
    /// not a catch-up.
    #[test]
    fn the_watch_logs_one_catch_up_line() {
        let mut w = NoticeWatch::default();
        // Still behind: no line, and the watch keeps waiting on that build.
        assert_eq!(w.observe(Some("0.4.4"), "v0.5.1"), None);
        assert_eq!(w.observe(Some("0.4.4"), "v0.5.1"), None);
        assert_eq!(w.waiting_on(), Some("0.4.4"));
        // Caught up: exactly one line, naming both ends.
        assert_eq!(
            w.observe(Some("0.5.1"), "v0.5.1").as_deref(),
            Some("agent 0.4.4 -> 0.5.1")
        );
        assert_eq!(w.waiting_on(), None);
        assert_eq!(w.observe(Some("0.5.1"), "v0.5.1"), None, "logged twice");
        // An absent or unreadable version neither logs nor forgets.
        assert_eq!(w.observe(Some("0.4.4"), "v0.5.1"), None);
        assert_eq!(w.observe(None, "v0.5.1"), None);
        assert_eq!(w.observe(Some("dev"), "v0.5.1"), None);
        assert_eq!(w.waiting_on(), Some("0.4.4"));
        // A host that overtakes the target also closes the loop.
        assert_eq!(
            w.observe(Some("0.6.0"), "v0.5.1").as_deref(),
            Some("agent 0.4.4 -> 0.6.0")
        );
        // A fresh watch does not inherit anything.
        let mut fresh = NoticeWatch::default();
        assert_eq!(fresh.observe(Some("0.5.1"), "v0.5.1"), None);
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
        assert!(agent_upgrade_command("v0.5.1").contains("--update"));
        assert!(agent_upgrade_command("v0.5.1").contains("ebbtop-install.sh"));
    }

    /// C4: the client and the agent admit the same release tags. The table is
    /// the one the agent's A6/C4 card names, so a target the client would push
    /// is exactly a target the agent accepts.
    #[test]
    fn the_stable_domain_is_the_one_the_agent_enforces() {
        for (raw, want) in [
            ("0.5.1", Some("v0.5.1")),
            ("0.5.1.0", Some("v0.5.1.0")),
            ("0.5", Some("v0.5")),
            ("0.5.1-rc.1", None),
            ("v0.5.1", Some("v0.5.1")),
            ("0.5.1.0.1", None),
        ] {
            assert_eq!(stable_target(raw).as_deref(), want, "{raw:?}");
        }
        // The domain is digits and dots only: no pre-release, no build
        // metadata, no leading uppercase tag, at least two components.
        for raw in [
            "1",
            "V0.5.1",
            "0.5.1+meta",
            "0.5.1-",
            "0..1",
            "0.5.1.alpha",
            "  ",
            "0.5.1234567890",
            "dev",
        ] {
            assert_eq!(stable_target(raw), None, "{raw:?} is outside the domain");
            assert!(stable_components(raw).is_none(), "{raw:?}");
        }
        // Missing trailing components count as zero, as the agent's
        // `is_newer` does.
        assert!(stable_agent_behind("0.5", "0.5.1"));
        assert!(!stable_agent_behind("0.5.0", "0.5"));
        assert!(!stable_agent_behind("0.5.1", "0.5"));
        assert!(stable_agent_behind("0.5.1.1", "0.6"));
        assert!(stable_agent_behind("v0.5.1", "0.5.2"));
        assert!(!stable_agent_behind("0.5.2", "0.5.2"));
        assert!(!stable_agent_behind("0.5.1-rc.1", "0.5.2"));
    }
}
