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

use ebbtop_core::update::is_update_available;

/// `CARGO_PKG_VERSION` of this build (workspace version).
pub fn current_version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

/// The exact command the notice names. It is a deliberate operator action:
/// the installer stages, probes and can roll the agent back. Nothing in the
/// GUI runs it.
pub const AGENT_UPGRADE_COMMAND: &str = "curl -fsSL https://github.com/Ebbwater/ebbtop/releases/latest/download/ebbtop-install.sh | bash -s -- --update";

/// Short label used in Settings and the source entry.
pub fn agent_version_label(version: Option<&str>) -> String {
    match version {
        Some(v) if !v.trim().is_empty() => format!("v{}", v.trim().trim_start_matches('v')),
        _ => "unknown".to_string(),
    }
}

/// True when the agent on a configured host is older than this client.
pub fn agent_behind(agent: &str, client: &str) -> bool {
    if agent.trim().is_empty() || client.trim().is_empty() {
        return false;
    }
    is_update_available(agent, client)
}

/// Decide whether the dismissible notice should be shown. A host that has
/// not reported a version, an up-to-date host, and a version the operator
/// already dismissed all stay quiet.
pub fn should_show_agent_notice(agent: Option<&str>, dismissed: &str, client: &str) -> bool {
    let Some(version) = agent else {
        return false;
    };
    let version = version.trim();
    if version.is_empty() || version == dismissed {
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
    }

    #[test]
    fn notice_is_quiet_when_unknown_equal_newer_or_dismissed() {
        assert!(!should_show_agent_notice(None, "", "0.3.3"));
        assert!(!should_show_agent_notice(Some(""), "", "0.3.3"));
        assert!(!should_show_agent_notice(Some("0.3.3"), "", "0.3.3"));
        assert!(!should_show_agent_notice(Some("0.3.4"), "", "0.3.3"));
        assert!(!should_show_agent_notice(Some("0.2.9"), "0.2.9", "0.3.3"));
        assert!(should_show_agent_notice(Some("0.2.9"), "", "0.3.3"));
        // A newer agent arriving after a dismissal raises a fresh notice.
        assert!(should_show_agent_notice(Some("0.2.10"), "0.2.9", "0.3.3"));
    }

    #[test]
    fn label_and_command_are_stable() {
        assert_eq!(agent_version_label(Some("0.3.3")), "v0.3.3");
        assert_eq!(agent_version_label(Some("v0.3.3")), "v0.3.3");
        assert_eq!(agent_version_label(None), "unknown");
        assert!(AGENT_UPGRADE_COMMAND.contains("--update"));
        assert!(AGENT_UPGRADE_COMMAND.contains("ebbtop-install.sh"));
    }
}
