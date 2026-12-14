//! Background release check + update dialog state (spec: hot-updater design, section 1).
//!
//! The check runs on a plain thread (never the UI thread, never blocking
//! startup): `GET` the web `/releases/latest` URL without following the
//! redirect, tag out of the `Location` header, semver-compare against
//! this build's `CARGO_PKG_VERSION`. The web endpoint costs no GitHub
//! API quota, so a rate-limited IP cannot break the check (the API's
//! 60/hour unauthenticated budget did exactly that). A failed check is
//! a quiet status-bar note + log line; the next check runs at the next
//! interval. Accepting records the approved version; `download_verified`
//! streams the asset to a privately created temp file next to `<dest>`,
//! hash-checks it against `SHA256SUMS`, and renames on success. Windows apply
//! spawns the installer detached (the caller then quits); macOS apply unzips
//! the staged bundle alongside, swaps it in keeping a `.bak` copy, and
//! relaunches with `open` (the caller then quits).

// The apply helpers below are Windows/macOS paths, cfg-selected at their call
// sites in app.rs; on a Linux dev build they are intentionally dead.
#![cfg_attr(target_os = "linux", allow(dead_code))]

use std::cmp::Ordering;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use ebbtop_core::update::{
    MACOS_ASSET, ReleaseAsset, SUMS_ASSET, WINDOWS_ASSET, compare_versions, is_update_available,
};

/// Web endpoint for the newest stable release (`/latest` already excludes
/// drafts and prereleases). Queried with redirects disabled: GitHub
/// answers 302 to `/releases/tag/<tag>`, and the tag is read from
/// `Location`. A plain web request, so it spends none of the GitHub
/// API's 60/hour unauthenticated budget, which a shared IP exhausts.
pub const RELEASES_LATEST_URL: &str = "https://github.com/Ebbwater/ebbtop/releases/latest";

/// Base for direct release-asset downloads (also web requests, no API
/// quota): `<base>/<tag>/<asset>`.
pub const RELEASE_DOWNLOAD_BASE_URL: &str = "https://github.com/Ebbwater/ebbtop/releases/download";

/// Fixed tag of the rolling Dev prerelease (`#132`, GitHub build only).
/// `/releases/latest` never points at a prerelease, so the Dev check reads
/// a fixed-version asset under this tag instead of the newest release.
/// Assets are downloaded from this tag too (`release_download_url("dev",
/// asset)`), while the *version* offered is the stamp inside the version
/// asset, never the tag.
pub const DEV_TAG: &str = "dev";

/// Plain-text Dev version asset: its first token is the current Dev stamp
/// (`<next-stable>-dev.<counter>`). Uploaded last by the dev workflow, so
/// its presence at a new value means the rest of the set is already there.
pub const DEV_VERSION_ASSET: &str = "ebbtop-dev-version.txt";

/// Fixed Dev-check URL (plain web request, no API quota, no `/latest`).
pub const DEV_VERSION_URL: &str =
    "https://github.com/Ebbwater/ebbtop/releases/download/dev/ebbtop-dev-version.txt";

/// Automatic re-check cadence from the spec.
pub const CHECK_INTERVAL: Duration = Duration::from_secs(24 * 3600);

/// This build's version, shared with the store-gated build (`version.rs`).
pub use crate::version::current_version;

/// Latest tag out of a `/releases/latest` redirect `Location` value: the
/// path segment after `/releases/tag/`. `None` when there is no such
/// segment, or it is empty or carries whitespace/control characters.
pub fn tag_from_release_location(location: &str) -> Option<String> {
    let path = location.split(['?', '#']).next()?;
    let tag = path.split("/releases/tag/").nth(1)?;
    let tag = tag.split('/').next()?;
    if tag.is_empty() || tag.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return None;
    }
    Some(tag.to_string())
}

/// Direct download URL for one asset of `tag` (web endpoint, no API quota).
pub fn release_download_url(tag: &str, asset: &str) -> String {
    format!("{RELEASE_DOWNLOAD_BASE_URL}/{tag}/{asset}")
}

/// The assets the apply flow can pick, with their direct download URLs for
/// `tag`. Built locally from the tag: every release assembly stages this
/// same fixed set, so no release-body fetch is needed to know the URLs.
fn known_release_assets(tag: &str) -> Vec<ReleaseAsset> {
    [WINDOWS_ASSET, MACOS_ASSET, INSTALL_PS1_ASSET, SUMS_ASSET]
        .into_iter()
        .map(|name| ReleaseAsset {
            name: name.to_string(),
            url: release_download_url(tag, name),
        })
        .collect()
}

/// True when `s` is a Dev stamp of the shape this build's updater and the
/// dev workflow share: `[v]<digits.digits...> -dev.<counter>` with a purely
/// numeric counter (`0.5.1-dev.42`). A stable tag, a word, or a stamp with
/// extra dotted parts is not a Dev version and must never be offered (or
/// mistaken for the running build) on the Dev channel.
pub fn is_dev_version(s: &str) -> bool {
    let t = s.trim();
    let t = t.strip_prefix('v').unwrap_or(t);
    let Some((base, counter)) = t.split_once("-dev.") else {
        return false;
    };
    let base_ok = !base.is_empty()
        && base
            .split('.')
            .all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()));
    let counter_ok = !counter.is_empty() && counter.bytes().all(|b| b.is_ascii_digit());
    base_ok && counter_ok
}

/// The release base of a version: everything before the first `-`, with any
/// leading `v` stripped (`0.5.1-dev.42` -> `0.5.1`, `v0.5.1` -> `0.5.1`).
/// The migration rule (#132) compares bases, because the plain numeric
/// compare ranks every `dev.N > 0` above its own base stable.
pub fn version_base(s: &str) -> &str {
    let t = s.trim();
    let t = t.strip_prefix('v').unwrap_or(t);
    t.split('-').next().unwrap_or(t)
}

/// Dev version out of a version-asset body: the first whitespace-separated
/// token, kept only when it is a Dev-shaped stamp. Anything else (empty
/// body, prose, a bare stable tag) is not a version this channel can offer.
pub fn parse_dev_version_body(body: &str) -> Option<String> {
    let token = body.split_whitespace().next()?;
    is_dev_version(token).then(|| token.to_string())
}

/// The stable tag the Dev -> Stable migration (#132) may surface for
/// `current`, or `None` when it must not.
///
/// The rule, all of it load-bearing:
/// * `current` is itself a Dev build — a stable build on the Dev channel
///   has nothing to migrate (and must not be re-offered its own version).
/// * the fetched stable tag is a real stable-domain version (the
///   `/latest` redirect only ever names one; anything else is refused).
/// * the stable *base* is greater than or equal to the running Dev
///   build's *base* — so `0.5.1-dev.42` is offered stable `0.5.1` (equal
///   bases) and `0.5.2`, but never `0.5.0` (an older base is a downgrade).
/// * it is not the version already running, by the plain compare.
///
/// The equal-bases case deliberately overrides downgrade protection: the
/// plain compare ranks the dev build above its base stable, yet that
/// stable is exactly the release the dev build was based on, and stranding
/// the user above it is the failure this rule exists to prevent.
fn stable_migration_tag(current: &str, stable_fetched: &Result<String, String>) -> Option<String> {
    let Ok(raw) = stable_fetched else {
        return None;
    };
    let tag = raw.trim();
    if tag.is_empty()
        || !is_dev_version(current)
        || crate::version::stable_components(tag).is_none()
        || compare_versions(current, tag) == Ordering::Equal
        || compare_versions(version_base(tag), version_base(current)) == Ordering::Less
    {
        return None;
    }
    Some(tag.to_string())
}

/// Outcome of one finished check. `Available` carries the release's
/// asset list so the download step needs no second fetch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CheckOutcome {
    Available {
        version: String,
        assets: Vec<ReleaseAsset>,
        /// Dev -> Stable migration (#132): `version`/`assets` name the
        /// stable release, not a Dev build, so the dialog can say so
        /// plainly. Accepting it never switches the configured channel.
        stable_migration: bool,
        /// First fully-compatible agent for `version` (see
        /// `version::min_agent_for_client`), when the offered release
        /// crosses a breaking wire/carrier change. Drives the dialog's
        /// preflight warning only: the core's legacy-carrier fallback
        /// keeps older agents working, so this never hard-blocks an
        /// update (a block would trap updates for unreachable/unknown
        /// hosts and cannot apply to Store builds, which have no
        /// updater dialog at all).
        min_agent: Option<String>,
    },
    UpToDate {
        version: String,
    },
    Failed(String),
}

/// Preflight result for one offered client release: which configured
/// hosts run an agent behind the release's minimum compatible agent,
/// and which have not reported a readable version at all.
///
/// Warning + acknowledgement only, never a hard block: the core's
/// legacy-carrier fallback keeps older agents working after the client
/// updates, a hard block would trap updates forever for hosts that are
/// unreachable or never report, and Store builds (which auto-update with
/// no dialog) cannot be blocked this way at all. Clicking Download in
/// the dialog after seeing this warning is the acknowledgement.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentPreflight {
    pub min_agent: String,
    pub behind: Vec<String>,
    pub unknown: Vec<String>,
}

/// Classify `sources` — `(host name, reported agent version)` in
/// configured order — against `min_agent`. A host is behind only when
/// its version is readable (`agent_version_label` parses it) and older
/// than the minimum; a missing or unreadable version is unknown, never
/// behind. Source order is preserved in both lists.
pub fn agent_preflight(sources: &[(String, Option<String>)], min_agent: &str) -> AgentPreflight {
    let mut behind = Vec::new();
    let mut unknown = Vec::new();
    for (name, version) in sources {
        match version {
            Some(v) if crate::version::agent_version_label(Some(v)).is_some() => {
                if crate::version::agent_behind(v, min_agent) {
                    behind.push(name.clone());
                }
            }
            _ => unknown.push(name.clone()),
        }
    }
    AgentPreflight {
        min_agent: min_agent.to_string(),
        behind,
        unknown,
    }
}

/// Decide the outcome of a check from this build's version and the fetch
/// result (latest tag or transport error).
pub fn decide(current: &str, fetched: Result<String, String>) -> CheckOutcome {
    match fetched {
        Err(e) => CheckOutcome::Failed(e),
        Ok(raw) => {
            let tag = raw.trim().to_string();
            if tag.is_empty() {
                CheckOutcome::Failed("no release tag".into())
            } else if is_update_available(current, &tag) {
                let min_agent = crate::version::min_agent_for_client(&tag).map(|s| s.to_string());
                CheckOutcome::Available {
                    assets: known_release_assets(&tag),
                    version: tag,
                    stable_migration: false,
                    min_agent,
                }
            } else {
                CheckOutcome::UpToDate { version: tag }
            }
        }
    }
}

/// Decide the outcome of a Dev-channel check (#132) from this build's
/// version and the two fetches: the Dev version asset and the newest
/// stable tag.
///
/// Precedence, deliberate:
/// 1. The Dev fetch failed (or carries no Dev-shaped stamp): `Failed`.
///    The stable fetch is not consulted for an offer the dev channel
///    itself could not prove. Real fetchers map every transport failure
///    to the one detail-free string, exactly as the stable check does.
/// 2. Dev -> Stable migration: a running Dev build whose base the newest
///    stable has reached (see `stable_migration_tag`) is offered that
///    stable release, its assets under the stable tag. This outranks a
///    newer Dev stamp: the stable is the release the dev build was based
///    on, and surfacing it instead of silently staying above it is the
///    point of the channel's exit. The channel setting is untouched;
///    leaving Dev stays the user's Settings choice.
/// 3. A newer Dev stamp: offered, assets under the fixed `dev` tag,
///    version keyed on the stamp string itself (prompt-once state).
/// 4. Otherwise up to date at the fetched Dev stamp. An older or equal
///    Dev stamp is never offered (downgrade protection), and a failed
///    stable fetch only disables step 2 — it never suppresses a proven
///    newer Dev build from step 3.
pub fn decide_dev(
    current: &str,
    dev_fetched: Result<String, String>,
    stable_fetched: Result<String, String>,
) -> CheckOutcome {
    match dev_fetched {
        Err(e) => CheckOutcome::Failed(e),
        Ok(raw) => {
            let Some(dev) = parse_dev_version_body(&raw) else {
                return CheckOutcome::Failed("no release tag".into());
            };
            if let Some(tag) = stable_migration_tag(current, &stable_fetched) {
                let min_agent = crate::version::min_agent_for_client(&tag).map(|s| s.to_string());
                return CheckOutcome::Available {
                    assets: known_release_assets(&tag),
                    version: tag,
                    stable_migration: true,
                    min_agent,
                };
            }
            if is_update_available(current, &dev) {
                let min_agent = crate::version::min_agent_for_client(&dev).map(|s| s.to_string());
                CheckOutcome::Available {
                    assets: known_release_assets(DEV_TAG),
                    version: dev,
                    stable_migration: false,
                    min_agent,
                }
            } else {
                CheckOutcome::UpToDate { version: dev }
            }
        }
    }
}

/// Dialog-level status owned by the GUI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateStatus {
    Idle,
    Checking,
    Available {
        version: String,
        assets: Vec<ReleaseAsset>,
        /// Dev -> Stable migration offer (#132); see
        /// `CheckOutcome::Available::stable_migration`.
        stable_migration: bool,
        /// First fully-compatible agent for `version`; see
        /// `CheckOutcome::Available::min_agent`.
        min_agent: Option<String>,
    },
    UpToDate {
        version: String,
    },
    Failed(String),
    /// User approved this version; the dialog starts the verified
    /// download for it on the next frame.
    Accepted {
        version: String,
        assets: Vec<ReleaseAsset>,
        stable_migration: bool,
        min_agent: Option<String>,
    },
    /// Verified download in flight; `done` is bytes written so far.
    Downloading {
        version: String,
        done: u64,
    },
    /// Verified download on disk, ready for the platform apply step.
    Ready {
        version: String,
        path: std::path::PathBuf,
    },
}

/// One extra release file fetched (and hash-verified against the same
/// `SHA256SUMS`) before the main asset on the download thread. Windows
/// uses it for `install.ps1`, which is not the restart payload but must be
/// present for the apply step.
#[derive(Debug, Clone)]
pub struct ExtraDownload {
    pub url: String,
    pub sums_url: String,
    pub asset: String,
    pub dest: std::path::PathBuf,
}

/// Background check plus prompt bookkeeping. The fetch runs on a spawned
/// thread and reports back over a channel; `poll()` drains it without
/// blocking. `fetch` is injected so tests never touch the network.
pub struct UpdateCheck {
    status: UpdateStatus,
    last_check: Option<Instant>,
    interval: Duration,
    rx: Option<mpsc::Receiver<CheckOutcome>>,
    /// Version already prompted for: decline re-prompts only for a newer tag.
    notified: Option<String>,
    /// In-flight verified download: outcome plus byte-progress channels,
    /// and the version/path they belong to.
    dl_rx: Option<mpsc::Receiver<Result<(), String>>>,
    dl_prog: Option<mpsc::Receiver<u64>>,
    dl_job: Option<(String, std::path::PathBuf)>,
}

impl UpdateCheck {
    pub fn new() -> Self {
        Self::with_interval(CHECK_INTERVAL)
    }

    pub fn with_interval(interval: Duration) -> Self {
        Self {
            status: UpdateStatus::Idle,
            last_check: None,
            interval,
            rx: None,
            notified: None,
            dl_rx: None,
            dl_prog: None,
            dl_job: None,
        }
    }

    /// Restore persisted check state: `last_check_ms` is unix millis
    /// (0 = never checked), `skipped` a declined release tag. A future
    /// timestamp (clock skew) counts as due rather than parking checks.
    pub fn with_persisted(last_check_ms: u64, skipped: String, now_ms: u64) -> Self {
        let mut u = Self::new();
        if last_check_ms != 0
            && let Some(age_ms) = now_ms.checked_sub(last_check_ms)
        {
            u.last_check = Some(Instant::now() - Duration::from_millis(age_ms));
        }
        if !skipped.is_empty() {
            u.notified = Some(skipped);
        }
        u
    }

    pub fn status(&self) -> &UpdateStatus {
        &self.status
    }

    /// True when no check is running and the last one is older than the
    /// interval (or never ran).
    pub fn due(&self) -> bool {
        if self.rx.is_some() {
            return false;
        }
        match self.last_check {
            None => true,
            Some(t) => t.elapsed() >= self.interval,
        }
    }

    /// Spawn the stable check thread. No-op while one is already running. The
    /// thread compares against this build's version and posts the outcome;
    /// the caller never blocks.
    pub fn start(&mut self, fetch: impl FnOnce() -> Result<String, String> + Send + 'static) {
        self.start_inner(move |current| decide(&current, fetch()));
    }

    /// Spawn the Dev-channel check thread (#132): `fetch_dev` reads the
    /// fixed version asset, `fetch_stable` the newest stable tag, both off
    /// the UI thread. A failed Dev fetch short-circuits the stable fetch
    /// (the outcome is already `Failed`); the prompt-once state and the
    /// 24 h `due()` cadence are the same shared state as the stable check,
    /// keyed for Dev offers on the Dev stamp string itself.
    pub fn start_dev(
        &mut self,
        fetch_dev: impl FnOnce() -> Result<String, String> + Send + 'static,
        fetch_stable: impl FnOnce() -> Result<String, String> + Send + 'static,
    ) {
        self.start_inner(move |current| {
            let dev = fetch_dev();
            let stable = if dev.is_ok() {
                fetch_stable()
            } else {
                Err("update check unavailable".to_string())
            };
            decide_dev(&current, dev, stable)
        });
    }

    /// Shared spawn for both channels: one thread, one outcome channel, one
    /// `Checking` status. `decide_once` receives this build's version on
    /// the spawned thread and runs the channel's fetches there.
    fn start_inner(&mut self, decide_once: impl FnOnce(String) -> CheckOutcome + Send + 'static) {
        if self.rx.is_some() {
            return;
        }
        let (tx, rx) = mpsc::channel();
        self.rx = Some(rx);
        self.status = UpdateStatus::Checking;
        let current = current_version().to_string();
        let spawned = std::thread::Builder::new()
            .name("ebbtop-update-check".into())
            .spawn(move || {
                let _ = tx.send(decide_once(current));
            });
        if spawned.is_err() {
            // Practically unreachable; park the retry at the next interval
            // instead of hot-looping a spawn failure every frame.
            self.rx = None;
            self.last_check = Some(Instant::now());
            self.status = UpdateStatus::Failed("could not start check thread".into());
        }
    }

    /// Drain a finished check or download into `status`. Returns true on
    /// a transition (including download progress, so the dialog repaints).
    pub fn poll(&mut self) -> bool {
        if self.poll_download() {
            return true;
        }
        let Some(rx) = &self.rx else { return false };
        match rx.try_recv() {
            Err(mpsc::TryRecvError::Empty) => false,
            Err(mpsc::TryRecvError::Disconnected) => {
                self.rx = None;
                self.last_check = Some(Instant::now());
                self.status = UpdateStatus::Failed("check thread ended".into());
                true
            }
            Ok(outcome) => {
                self.rx = None;
                self.last_check = Some(Instant::now());
                self.status = match outcome {
                    CheckOutcome::Available {
                        version,
                        assets,
                        stable_migration,
                        min_agent,
                    } => UpdateStatus::Available {
                        version,
                        assets,
                        stable_migration,
                        min_agent,
                    },
                    CheckOutcome::UpToDate { version } => UpdateStatus::UpToDate { version },
                    CheckOutcome::Failed(e) => UpdateStatus::Failed(e),
                };
                true
            }
        }
    }

    /// Drain the in-flight download: progress bytes refresh `Downloading`,
    /// the outcome lands in `Ready` or `Failed`. True on any change.
    fn poll_download(&mut self) -> bool {
        let mut changed = false;
        if let Some(prog) = &self.dl_prog
            && let Ok(done) = prog.try_recv()
        {
            // Keep only the latest count; the dialog reads it per frame.
            let mut last = done;
            while let Ok(n) = prog.try_recv() {
                last = n;
            }
            if let UpdateStatus::Downloading { done: d, .. } = &mut self.status {
                *d = last;
                changed = true;
            }
        }
        let done = match &self.dl_rx {
            Some(rx) => match rx.try_recv() {
                Err(mpsc::TryRecvError::Empty) => None,
                Err(mpsc::TryRecvError::Disconnected) => {
                    Some(Err("download thread ended".to_string()))
                }
                Ok(r) => Some(r),
            },
            None => None,
        };
        if let Some(outcome) = done {
            self.dl_rx = None;
            self.dl_prog = None;
            let (version, path) = self.dl_job.take().unwrap_or_default();
            self.status = match outcome {
                Ok(()) => UpdateStatus::Ready { version, path },
                Err(e) => UpdateStatus::Failed(e),
            };
            changed = true;
        }
        changed
    }

    /// Start the verified download on a thread; status moves to
    /// `Downloading` at once. No-op while one is already running. When
    /// `extra` is present (Windows `install.ps1`), it is verified first on
    /// the same thread; the outcome still lands in `Ready`/`Failed` as one
    /// job, and a failed main asset removes the extra again so a failed
    /// update leaves no files behind.
    pub fn start_download(
        &mut self,
        version: String,
        asset_url: String,
        sums_url: String,
        asset: String,
        dest: std::path::PathBuf,
        extra: Option<ExtraDownload>,
    ) {
        if self.dl_rx.is_some() {
            return;
        }
        let (out_tx, out_rx) = mpsc::channel();
        let (prog_tx, prog_rx) = mpsc::channel();
        self.dl_rx = Some(out_rx);
        self.dl_prog = Some(prog_rx);
        self.dl_job = Some((version.clone(), dest.clone()));
        self.status = UpdateStatus::Downloading { version, done: 0 };
        std::thread::Builder::new()
            .name("ebbtop-update-download".into())
            .spawn(move || {
                let outcome = match &extra {
                    Some(x) => {
                        // Progress of the helper file would pollute the
                        // dialog's MB counter; verify it on a dropped
                        // receiver instead.
                        let (null_tx, _) = mpsc::channel();
                        match download_verified(&x.url, &x.sums_url, &x.asset, &x.dest, &null_tx) {
                            Err(e) => Err(e),
                            Ok(()) => {
                                download_verified(&asset_url, &sums_url, &asset, &dest, &prog_tx)
                                    .inspect_err(|_e| {
                                        let _ = std::fs::remove_file(&x.dest);
                                    })
                            }
                        }
                    }
                    None => download_verified(&asset_url, &sums_url, &asset, &dest, &prog_tx),
                };
                let _ = out_tx.send(outcome);
            })
            .ok();
    }

    /// True when the dialog should pop: an unprompted available version.
    pub fn should_prompt(&self) -> bool {
        match &self.status {
            UpdateStatus::Available { version, .. } => self.notified.as_ref() != Some(version),
            _ => false,
        }
    }

    /// The dialog popped for the current version (Available prompt or
    /// Ready restart): that tag stays quiet until a newer one appears.
    pub fn mark_notified(&mut self) {
        match &self.status {
            UpdateStatus::Available { version, .. } | UpdateStatus::Ready { version, .. } => {
                self.notified = Some(version.clone());
            }
            _ => {}
        }
    }

    /// User approved the available version; the dialog starts the verified
    /// download for it on the next frame.
    pub fn accept(&mut self) {
        if let UpdateStatus::Available {
            version,
            assets,
            stable_migration,
            min_agent,
        } = &self.status
        {
            self.status = UpdateStatus::Accepted {
                version: version.clone(),
                assets: assets.clone(),
                stable_migration: *stable_migration,
                min_agent: min_agent.clone(),
            };
        }
    }

    /// Test hook: place the state machine in any status.
    #[cfg(test)]
    pub fn test_set_status(&mut self, status: UpdateStatus) {
        self.status = status;
    }

    /// Move to `Failed` with a caller-made message (unserved platform,
    /// missing bundle, apply refusal). The dialog shows it with a retry.
    pub(crate) fn set_failed(&mut self, msg: String) {
        self.status = UpdateStatus::Failed(msg);
    }

    /// User declined the available version; stays quiet until a newer tag.
    /// Status keeps the version so the Updates tab can still offer it.
    pub fn decline(&mut self) {
        self.mark_notified();
    }
}

impl Default for UpdateCheck {
    fn default() -> Self {
        Self::new()
    }
}

/// Default fetch: the newest release tag, read off the web endpoint's
/// redirect `Location` (see `RELEASES_LATEST_URL`). Plain thread +
/// blocking client; never called on the UI thread. Every failure maps
/// to one short, detail-free string: the status bar shows it as-is,
/// and a raw HTTP error (the old API 403 rate-limit text, with URL and
/// status) must never reach the user.
pub fn fetch_latest_release() -> Result<String, String> {
    let unavailable = || "update check unavailable".to_string();
    let client = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(20))
        .user_agent(format!("ebbtop/{}", current_version()))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|_| unavailable())?;
    let resp = client
        .get(RELEASES_LATEST_URL)
        .send()
        .map_err(|_| unavailable())?;
    if !resp.status().is_redirection() {
        return Err(unavailable());
    }
    let location = resp
        .headers()
        .get(reqwest::header::LOCATION)
        .and_then(|v| v.to_str().ok())
        .ok_or_else(unavailable)?;
    tag_from_release_location(location).ok_or_else(unavailable)
}

/// Dev-channel fetch (#132): the current Dev stamp out of the fixed
/// plain-text version asset (`DEV_VERSION_URL`). Unlike the stable check
/// this one follows redirects (a release download answers with a redirect
/// to the asset CDN; that is the body we want, not a tag). Every failure —
/// transport, non-success status, or a body whose first token is not a
/// Dev-shaped stamp — maps to the same one detail-free string as the
/// stable check, so a failed Dev check is exactly as quiet as a failed
/// stable one and no URL or status ever reaches the status bar or logs.
pub fn fetch_dev_version() -> Result<String, String> {
    let unavailable = || "update check unavailable".to_string();
    let client = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(20))
        .user_agent(format!("ebbtop/{}", current_version()))
        .build()
        .map_err(|_| unavailable())?;
    let resp = client
        .get(DEV_VERSION_URL)
        .send()
        .map_err(|_| unavailable())?;
    if !resp.status().is_success() {
        return Err(unavailable());
    }
    let body = resp.text().map_err(|_| unavailable())?;
    parse_dev_version_body(&body).ok_or_else(unavailable)
}

/// Download destination for a release asset: the OS temp dir, named
/// `ebbtop-update-<version>-<asset>` with the version sanitized to
/// filename-safe characters (a hostile tag must not escape the name).
pub fn download_dest_path(version: &str, asset: &str) -> std::path::PathBuf {
    let safe: String = version
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '.' || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let name = if safe.is_empty() {
        "update".to_string()
    } else {
        safe
    };
    std::env::temp_dir().join(format!("ebbtop-update-{name}-{asset}"))
}

/// Bundle dir for a running executable: the nearest ancestor ending in
/// `.app`, or `None` when not running from a bundle (dev builds, tests).
/// Takes the exe path so tests can pass fake ones on any platform.
pub fn app_bundle_dir(exe: &std::path::Path) -> Option<std::path::PathBuf> {
    exe.ancestors()
        .find(|a| a.extension().is_some_and(|e| e.eq_ignore_ascii_case("app")))
        .map(|a| a.to_path_buf())
}

/// Sibling temp path for a verified download: an exclusively created file in
/// the destination's own directory, so the final rename is atomic and no other
/// process can have placed (or raced us to) the name.
///
/// C1: the old predictable `<dest>.tmp` let another local user pre-create the
/// path (or a symlink at it) and have their bytes renamed into `dest`. The
/// name now carries the pid, a process-wide sequence, and a timestamp, and
/// `create_new(true)` makes the kernel refuse an existing name outright, so
/// the file this download writes is a file nobody else can have opened.
#[cfg(unix)]
const OWNED_TEMP_MODE: u32 = 0o600;

fn create_owned_temp(
    dest: &std::path::Path,
) -> Result<(std::path::PathBuf, std::fs::File), String> {
    use std::io::ErrorKind;
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let dir = match dest.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => std::path::Path::new("."),
    };
    let base = dest
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "download".to_string());
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    for attempt in 0..16u32 {
        let seq = SEQ.fetch_add(1, Ordering::Relaxed);
        let path = dir.join(format!(
            ".{base}.{}.{seq}.{nanos}.{attempt}.tmp",
            std::process::id()
        ));
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(OWNED_TEMP_MODE);
        }
        match opts.open(&path) {
            Ok(file) => return Ok((path, file)),
            Err(e) if e.kind() == ErrorKind::AlreadyExists => continue,
            Err(e) => {
                return Err(format!("download temp in {}: {e}", dir.to_string_lossy()));
            }
        }
    }
    Err("download: could not create a private temporary file".into())
}

/// URL with any `?query` dropped. Update artifacts are public, but callers
/// may reuse token-carrying URLs; errors and logs must never carry them.
fn scrub_url(url: &str) -> &str {
    url.split('?').next().unwrap_or(url)
}

/// Blocking download client shared by the verified-download path. Plain
/// thread use only, never the UI thread.
fn download_client() -> Result<reqwest::blocking::Client, String> {
    reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(120))
        .user_agent(format!("ebbtop/{}", current_version()))
        .build()
        .map_err(|e| e.to_string())
}

/// Download the release asset at `url`, verify its SHA-256 against the
/// `asset` line of the `SHA256SUMS` text at `sums_url`, and move it to
/// `dest` (spec design, section 2).
///
/// Bytes stream to a privately created temp file next to `<dest>` with
/// cumulative byte counts on `progress` (a dropped receiver is not an error);
/// the hash is computed over the stream and compared before anything touches
/// `dest`. Any failure —
/// sums fetch, missing sums line, transport abort, hash mismatch, rename —
/// deletes the partial and returns an error that never contains a URL
/// query (where tokens travel).
pub fn download_verified(
    url: &str,
    sums_url: &str,
    asset: &str,
    dest: &std::path::Path,
    progress: &mpsc::Sender<u64>,
) -> Result<(), String> {
    download_verified_hash(url, sums_url, asset, dest, progress).map(|_| ())
}

/// Same verified download, returning the hex SHA-256 the bytes actually had.
///
/// A caller that must state the digest to somebody else (the pushed agent
/// upgrade sends it as `X-Ebbtop-Sha256`) gets it from the one place that
/// verified it, so there is no second hasher and no second read of the file to
/// disagree with the check that was just made.
pub fn download_verified_hash(
    url: &str,
    sums_url: &str,
    asset: &str,
    dest: &std::path::Path,
    progress: &mpsc::Sender<u64>,
) -> Result<String, String> {
    let (tmp, mut file) = create_owned_temp(dest)?;
    let result = download_verified_inner(url, sums_url, asset, &mut file, progress);
    // Close before the rename: Windows refuses to replace a file that is still
    // open, and the partial is removed on error either way.
    drop(file);
    match result {
        Ok(digest) => {
            std::fs::rename(&tmp, dest).map_err(|e| format!("download {}: {e}", scrub_url(url)))?;
            Ok(digest)
        }
        Err(e) => {
            let _ = std::fs::remove_file(&tmp);
            Err(e)
        }
    }
}

/// Same verified download, but the verified bytes themselves are returned
/// instead of a path: the caller gets the exact buffer whose SHA-256 matched the
/// trusted `SHA256SUMS` line, so there is no verify-then-reopen handoff.
///
/// This is the pushed agent upgrade's path (C1): the POST body is this vector,
/// not a pathname another process could have replaced between the check and the
/// request. It shares [`download_verified_inner`]'s single hasher and the one
/// `SHA256SUMS` parse in `ebbtop_core::update`; it is not a second downloader.
pub fn download_verified_buffer(
    url: &str,
    sums_url: &str,
    asset: &str,
    progress: &mpsc::Sender<u64>,
) -> Result<(Vec<u8>, String), String> {
    let mut bytes = Vec::new();
    let digest = download_verified_inner(url, sums_url, asset, &mut bytes, progress)?;
    Ok((bytes, digest))
}

/// One verified-download implementation: the bytes are streamed once, sunk
/// (to a file or to memory), and hashed in the same pass. Any failure leaves
/// nothing behind in the sink the caller can use.
fn download_verified_inner(
    url: &str,
    sums_url: &str,
    asset: &str,
    sink: &mut dyn std::io::Write,
    progress: &mpsc::Sender<u64>,
) -> Result<String, String> {
    use ebbtop_core::update::{find_hash_for_asset, hashes_match};
    use sha2::Digest;
    use std::io::Read;

    let client = download_client()?;
    let sums = client
        .get(sums_url)
        .send()
        .map_err(|e| format!("sums fetch {}: {e}", scrub_url(sums_url)))?
        .error_for_status()
        .map_err(|e| format!("sums fetch {}: {e}", scrub_url(sums_url)))?
        .text()
        .map_err(|e| format!("sums fetch {}: {e}", scrub_url(sums_url)))?;
    let expected = find_hash_for_asset(&sums, asset)
        .ok_or_else(|| format!("no hash for {asset} in {}", scrub_url(sums_url)))?;

    let mut resp = client
        .get(url)
        .send()
        .map_err(|e| format!("download {}: {e}", scrub_url(url)))?
        .error_for_status()
        .map_err(|e| format!("download {}: {e}", scrub_url(url)))?;
    let mut hasher = sha2::Sha256::new();
    let mut done: u64 = 0;
    let mut chunk = [0u8; 65536];
    loop {
        let n = resp
            .read(&mut chunk)
            .map_err(|e| format!("download {}: {e}", scrub_url(url)))?;
        if n == 0 {
            break;
        }
        sink.write_all(&chunk[..n])
            .map_err(|e| format!("download {}: {e}", scrub_url(url)))?;
        hasher.update(&chunk[..n]);
        done += n as u64;
        let _ = progress.send(done);
    }
    sink.flush()
        .map_err(|e| format!("download {}: {e}", scrub_url(url)))?;
    let digest = hasher.finalize();
    let mut actual = String::with_capacity(64);
    for b in digest.iter() {
        actual.push_str(&format!("{b:02x}"));
    }
    if !hashes_match(&expected, &actual) {
        return Err(format!("hash mismatch for {asset} from {}", scrub_url(url)));
    }
    Ok(actual)
}

/// Startup shortcut name managed by `deploy/windows/install.ps1`.
pub const STARTUP_SHORTCUT_NAME: &str = "EbbTop.lnk";

/// Installer script asset in a release (Windows only). It is hash-covered
/// by the same `SHA256SUMS` file as the exe, so the updater verifies it
/// the same way. The running install does not keep a copy (the script only
/// copies the exe into `%LOCALAPPDATA%\ebbtop`), so the updater downloads
/// it fresh from the release into the temp dir next to the exe.
pub const INSTALL_PS1_ASSET: &str = "install.ps1";

/// Temp path for the downloaded installer script of a release version.
/// Same scheme as the exe download, so restart derives it from the version
/// alone without carrying a second path through `UpdateStatus`.
pub fn windows_installer_dest(version: &str) -> std::path::PathBuf {
    download_dest_path(version, INSTALL_PS1_ASSET)
}

/// Extra download for the Windows installer script of a release: the
/// script's URL out of the release asset list, verified against the same
/// `sums_url` as the exe, landing at [`windows_installer_dest`]. `None`
/// when the release carries no `install.ps1` — the caller then fails the
/// update instead of restarting without an installer.
pub fn windows_installer_extra(
    version: &str,
    assets: &[ReleaseAsset],
    sums_url: &str,
) -> Option<ExtraDownload> {
    let url = assets
        .iter()
        .find(|a| a.name == INSTALL_PS1_ASSET)?
        .url
        .clone();
    Some(ExtraDownload {
        url,
        sums_url: sums_url.to_string(),
        asset: INSTALL_PS1_ASSET.to_string(),
        dest: windows_installer_dest(version),
    })
}

/// Full path of the Startup shortcut for a config dir (on Windows:
/// `%APPDATA%\Microsoft\Windows\Start Menu\Programs\Startup\EbbTop.lnk`).
/// Takes the dir so tests can pass a scratch dir on any platform.
pub fn startup_shortcut_path(config_dir: &std::path::Path) -> std::path::PathBuf {
    config_dir
        .join("Microsoft")
        .join("Windows")
        .join("Start Menu")
        .join("Programs")
        .join("Startup")
        .join(STARTUP_SHORTCUT_NAME)
}

/// True when the Startup shortcut exists under `config_dir`.
pub fn autostart_enabled_in(config_dir: &std::path::Path) -> bool {
    startup_shortcut_path(config_dir).is_file()
}

/// True when the Startup shortcut exists (spec section 3: preserve
/// Autostart by passing `-Autostart` to `install.ps1`).
pub fn autostart_enabled() -> bool {
    dirs::config_dir()
        .map(|d| autostart_enabled_in(&d))
        .unwrap_or(false)
}

/// argv for the Windows apply step (spec design, section 3): `powershell
/// -ExecutionPolicy Bypass -File <install.ps1> -Exe <downloaded exe>`,
/// plus `-Autostart` when the Startup shortcut exists so the swapped
/// install keeps its autostart shortcut. `argv[0]` is the program; the
/// rest are its arguments.
pub fn windows_apply_argv(
    install_ps1: &std::path::Path,
    downloaded_exe: &std::path::Path,
    autostart: bool,
) -> Vec<String> {
    let mut argv = vec![
        "powershell".to_string(),
        "-ExecutionPolicy".to_string(),
        "Bypass".to_string(),
        "-File".to_string(),
        install_ps1.to_string_lossy().into_owned(),
        "-Exe".to_string(),
        downloaded_exe.to_string_lossy().into_owned(),
    ];
    if autostart {
        argv.push("-Autostart".to_string());
    }
    argv
}

/// Detached child spawn: the installer outlives this process (it kills the
/// running exe and swaps in the verified download). On Windows the child gets
/// no console window, its own process group, and breaks away from any job so it
/// survives this GUI app exiting; its stdio is nulled because a GUI parent has
/// no console to inherit. Elsewhere a plain spawn (the apply step only runs on
/// Windows in practice).
fn spawn_detached(program: &str, args: &[String]) -> std::io::Result<()> {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        const CREATE_BREAKAWAY_FROM_JOB: u32 = 0x0100_0000;
        std::process::Command::new(program)
            .args(args)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .creation_flags(CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP | CREATE_BREAKAWAY_FROM_JOB)
            .spawn()
            .map(|_| ())
    }
    #[cfg(not(windows))]
    {
        std::process::Command::new(program)
            .args(args)
            .spawn()
            .map(|_| ())
    }
}

/// Windows apply step (spec design, section 3): run
/// `powershell -ExecutionPolicy Bypass -File install.ps1 -Exe <download>`
/// detached so the script can kill this process, keep `.bak`, and swap the
/// exe; the caller then quits and the relaunched install takes over.
/// `-Autostart` is added when the Startup shortcut exists. Both files must
/// already exist — the download must be hash-verified first; nothing
/// spawns otherwise, so a bad path never kills the running app. The
/// updater never deletes `.bak`; rollback stays the script's `-Rollback`
/// path.
pub fn apply_update_windows(
    downloaded_exe: &std::path::Path,
    install_ps1: &std::path::Path,
) -> Result<(), String> {
    if !downloaded_exe.is_file() {
        return Err(format!("update file missing: {}", downloaded_exe.display()));
    }
    if !install_ps1.is_file() {
        return Err(format!(
            "installer script missing: {}",
            install_ps1.display()
        ));
    }
    let autostart = autostart_enabled();
    let argv = windows_apply_argv(install_ps1, downloaded_exe, autostart);
    spawn_detached(&argv[0], &argv[1..]).map_err(|e| format!("could not start installer: {e}"))
}

/// Staged bundle name inside the verified macOS download.
pub const MACOS_STAGED_APP: &str = "EbbTop.app";

/// Backup path for the running bundle: `<app>.bak` alongside it (the
/// rollback copy; the updater leaves it in place, like `install.ps1`).
pub fn macos_backup_path(running_app: &std::path::Path) -> std::path::PathBuf {
    let mut backup = running_app.as_os_str().to_owned();
    backup.push(".bak");
    std::path::PathBuf::from(backup)
}

/// Scratch dir for unpacking the staged bundle: alongside the running app
/// so the final renames stay on one filesystem. Owned by the updater; a
/// stale one from an interrupted update is cleared before reuse.
pub fn macos_stage_dir(running_app: &std::path::Path) -> std::path::PathBuf {
    running_app
        .parent()
        .unwrap_or(std::path::Path::new("."))
        .join(".ebbtop-update-stage")
}

/// argv to unpack the verified download into the stage dir. `unzip` ships
/// with macOS, so the updater needs no extra dependency; `-o` refreshes a
/// reused stage dir without prompting. `argv[0]` is the program; the rest
/// are its arguments.
pub fn macos_unzip_argv(staged_zip: &std::path::Path, stage_dir: &std::path::Path) -> Vec<String> {
    vec![
        "unzip".to_string(),
        "-o".to_string(),
        "-q".to_string(),
        staged_zip.to_string_lossy().into_owned(),
        "-d".to_string(),
        stage_dir.to_string_lossy().into_owned(),
    ]
}

/// argv to relaunch the swapped bundle: `open <app>`. Spawned detached;
/// the caller then quits and the new bundle takes over.
pub fn macos_relaunch_argv(running_app: &std::path::Path) -> Vec<String> {
    vec![
        "open".to_string(),
        running_app.to_string_lossy().into_owned(),
    ]
}

/// Run a macOS apply helper (`unzip`), mapping failures to updater errors
/// that name the step, never the full command line.
fn run_update_helper(program: &str, args: &[String], what: &str) -> Result<(), String> {
    let status = std::process::Command::new(program)
        .args(args)
        .status()
        .map_err(|e| format!("{what}: could not start {program}: {e}"))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("{what}: {program} exited with {status}"))
    }
}

/// macOS apply step (spec design, section 3): unpack the verified
/// `EbbTop.app.zip` alongside the running bundle, swap it in keeping a
/// `.bak` copy of the old app, relaunch with `open`, and return so the
/// caller can quit. The previous `.bak` is superseded by the
/// just-replaced app (like `install.ps1 -Force`), so the rollback path
/// always points at the prior build; the updater never removes `.bak`
/// afterwards. Both inputs must already exist — the download must be
/// hash-verified first; nothing spawns otherwise, so a bad path never
/// kills the running app. Reached from the dialog's Restart button; the
/// live run happens on a Mac.
pub fn apply_update_macos(
    staged_zip: &std::path::Path,
    running_app: &std::path::Path,
) -> Result<(), String> {
    if !staged_zip.is_file() {
        return Err(format!("update file missing: {}", staged_zip.display()));
    }
    if !running_app.is_dir() {
        return Err(format!("running app missing: {}", running_app.display()));
    }
    let stage = macos_stage_dir(running_app);
    let _ = std::fs::remove_dir_all(&stage);
    std::fs::create_dir_all(&stage)
        .map_err(|e| format!("could not stage update in {}: {e}", stage.display()))?;
    let unzip = macos_unzip_argv(staged_zip, &stage);
    run_update_helper(&unzip[0], &unzip[1..], "could not unpack update")?;
    let staged_app = stage.join(MACOS_STAGED_APP);
    if !staged_app.is_dir() {
        let _ = std::fs::remove_dir_all(&stage);
        return Err(format!("update is missing {}", MACOS_STAGED_APP));
    }
    let backup = macos_backup_path(running_app);
    let _ = std::fs::remove_dir_all(&backup);
    std::fs::rename(running_app, &backup)
        .map_err(|e| format!("could not back up running app: {e}"))?;
    if let Err(e) = std::fs::rename(&staged_app, running_app) {
        // Best-effort restore so the old bundle stays launchable.
        let _ = std::fs::rename(&backup, running_app);
        return Err(format!("could not install update: {e}"));
    }
    let _ = std::fs::remove_dir_all(&stage);
    let relaunch = macos_relaunch_argv(running_app);
    spawn_detached(&relaunch[0], &relaunch[1..]).map_err(|e| format!("could not relaunch: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `poll()` is non-blocking by design (the UI calls it every frame), so
    /// give the spawned check thread a moment to report before asserting.
    fn poll_settled(c: &mut UpdateCheck) -> bool {
        for _ in 0..500 {
            if c.poll() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        false
    }

    #[test]
    fn seeded_skip_suppresses_prompt_for_same_version() {
        let mut u = UpdateCheck::with_persisted(0, "v0.3.0".into(), 1_700_000_000_000);
        u.status = UpdateStatus::Available {
            version: "v0.3.0".into(),
            assets: Vec::new(),
            stable_migration: false,
            min_agent: None,
        };
        assert!(
            !u.should_prompt(),
            "skipped version must not re-prompt after restart"
        );
        u.status = UpdateStatus::Available {
            version: "v0.4.0".into(),
            assets: Vec::new(),
            stable_migration: false,
            min_agent: None,
        };
        assert!(u.should_prompt(), "a newer version must still prompt");
    }

    #[test]
    fn seeded_check_time_drives_due() {
        let now = 1_700_000_000_000u64;
        let fresh = UpdateCheck::with_persisted(now - 3_600_000, String::new(), now);
        assert!(!fresh.due(), "a check 1h ago is not due");
        let stale = UpdateCheck::with_persisted(now - 25 * 3_600_000, String::new(), now);
        assert!(stale.due(), "a check 25h ago is due");
        let never = UpdateCheck::with_persisted(0, String::new(), now);
        assert!(never.due(), "no persisted check is due");
    }

    #[test]
    fn tag_parses_out_of_release_location() {
        assert_eq!(
            tag_from_release_location("https://github.com/Ebbwater/ebbtop/releases/tag/v0.4.2")
                .as_deref(),
            Some("v0.4.2")
        );
        assert_eq!(
            tag_from_release_location("/Ebbwater/ebbtop/releases/tag/v1.2.3/").as_deref(),
            Some("v1.2.3")
        );
        assert_eq!(
            tag_from_release_location(
                "https://github.com/Ebbwater/ebbtop/releases/tag/v1.2.3?expanded=true"
            )
            .as_deref(),
            Some("v1.2.3")
        );
    }

    #[test]
    fn tag_rejects_locations_without_a_tag_segment() {
        assert_eq!(
            tag_from_release_location("https://github.com/Ebbwater/ebbtop/releases/latest"),
            None
        );
        assert_eq!(
            tag_from_release_location("https://github.com/Ebbwater/ebbtop/releases/tag/"),
            None
        );
        assert_eq!(tag_from_release_location(""), None);
        assert_eq!(tag_from_release_location("not a url"), None);
    }

    #[test]
    fn download_urls_are_built_from_the_tag() {
        assert_eq!(
            release_download_url("v0.4.2", "ebbtop.exe"),
            "https://github.com/Ebbwater/ebbtop/releases/download/v0.4.2/ebbtop.exe"
        );
        let assets = known_release_assets("v0.4.2");
        for name in ["ebbtop.exe", "EbbTop.app.zip", "install.ps1", "SHA256SUMS"] {
            assert_eq!(
                ebbtop_core::update::release_asset_url(&assets, name).as_deref(),
                Some(release_download_url("v0.4.2", name).as_str()),
                "missing asset {name}"
            );
        }
    }

    #[test]
    fn decide_available_only_when_newer() {
        match decide("0.2.0", Ok("v0.3.0".into())) {
            CheckOutcome::Available { version, .. } => assert_eq!(version, "v0.3.0"),
            other => panic!("expected Available, got {other:?}"),
        }
        assert_eq!(
            decide("0.3.0", Ok("v0.3.0".into())),
            CheckOutcome::UpToDate {
                version: "v0.3.0".into()
            }
        );
        assert_eq!(
            decide("0.4.0", Ok("v0.3.0".into())),
            CheckOutcome::UpToDate {
                version: "v0.3.0".into()
            }
        );
        assert_eq!(
            decide("0.2.0", Ok("   ".into())),
            CheckOutcome::Failed("no release tag".into())
        );
        assert_eq!(
            decide("0.2.0", Err("offline".into())),
            CheckOutcome::Failed("offline".into())
        );
    }

    #[test]
    fn decide_carries_asset_urls() {
        match decide("0.2.0", Ok("v9.9.9".into())) {
            CheckOutcome::Available {
                version,
                assets,
                stable_migration,
                min_agent,
            } => {
                assert_eq!(version, "v9.9.9");
                assert!(!stable_migration, "the stable channel never migrates");
                assert_eq!(min_agent.as_deref(), Some("0.5.3"));
                assert_eq!(
                    ebbtop_core::update::release_asset_url(&assets, "ebbtop.exe").as_deref(),
                    Some("https://github.com/Ebbwater/ebbtop/releases/download/v9.9.9/ebbtop.exe")
                );
                assert_eq!(
                    ebbtop_core::update::release_asset_url(
                        &assets,
                        ebbtop_core::update::SUMS_ASSET
                    )
                    .as_deref(),
                    Some("https://github.com/Ebbwater/ebbtop/releases/download/v9.9.9/SHA256SUMS")
                );
            }
            other => panic!("expected Available, got {other:?}"),
        }
    }

    #[test]
    fn preflight_splits_behind_unknown_and_current_in_order() {
        let sources: Vec<(String, Option<String>)> = vec![
            ("old".into(), Some("0.5.2".into())),
            ("silent".into(), None),
            ("current".into(), Some("0.5.3".into())),
            ("ahead".into(), Some("v0.6.0".into())),
            ("junk".into(), Some("not-a-version".into())),
            ("v-prefixed-old".into(), Some("v0.5.1".into())),
        ];
        let p = agent_preflight(&sources, "0.5.3");
        assert_eq!(p.min_agent, "0.5.3");
        // Order preserved; ahead/current are in neither list.
        assert_eq!(p.behind, vec!["old", "v-prefixed-old"]);
        assert_eq!(p.unknown, vec!["silent", "junk"]);
    }

    #[test]
    fn preflight_malformed_is_unknown_never_behind_and_empty_is_empty() {
        let p = agent_preflight(
            &[
                ("a".into(), Some("dev".into())),
                ("b".into(), Some("".into())),
                ("c".into(), Some("0..3".into())),
            ],
            "0.5.3",
        );
        assert!(p.behind.is_empty(), "malformed must not read as behind");
        assert_eq!(p.unknown, vec!["a", "b", "c"]);

        let empty = agent_preflight(&[], "0.5.3");
        assert_eq!(empty.min_agent, "0.5.3");
        assert!(empty.behind.is_empty() && empty.unknown.is_empty());
    }

    #[test]
    fn decide_carries_min_agent_for_breaking_releases_only() {
        match decide("0.5.2", Ok("v0.5.3".into())) {
            CheckOutcome::Available { min_agent, .. } => {
                assert_eq!(min_agent.as_deref(), Some("0.5.3"));
            }
            other => panic!("expected Available, got {other:?}"),
        }
        match decide("0.5.2", Ok("v0.5.2".into())) {
            // Not newer than current, so no offer at all; the None case is
            // exercised through a pre-break newer tag instead.
            CheckOutcome::UpToDate { .. } => {}
            other => panic!("expected UpToDate, got {other:?}"),
        }
        match decide("0.5.1", Ok("v0.5.2".into())) {
            CheckOutcome::Available { min_agent, .. } => assert_eq!(min_agent, None),
            other => panic!("expected Available, got {other:?}"),
        }
        // Dev offer: a stamp whose base crosses the break carries it.
        match decide_dev("0.5.3", Ok("0.5.4-dev.3".into()), Ok("v0.5.3".into())) {
            CheckOutcome::Available { min_agent, .. } => {
                assert_eq!(min_agent.as_deref(), Some("0.5.3"));
            }
            other => panic!("expected Available, got {other:?}"),
        }
    }

    // --- Dev channel (#132): stamp shape, decide_dev, prompt-once ---

    #[test]
    fn dev_stamp_shape_and_base() {
        for good in ["0.5.1-dev.42", "v0.5.1-dev.42", "0.5.2-dev.1", "1.0-dev.7"] {
            assert!(is_dev_version(good), "{good:?} is a Dev stamp");
        }
        for bad in [
            "0.5.1",
            "v0.5.1",
            "0.5.1-beta",
            "0.5.1-dev",
            "0.5.1-dev.",
            "0.5.1-dev.x",
            "0.5.1-dev.42.1",
            "-dev.42",
            "dev.42",
            "hello",
            "",
        ] {
            assert!(!is_dev_version(bad), "{bad:?} is not a Dev stamp");
        }
        assert_eq!(version_base("0.5.1-dev.42"), "0.5.1");
        assert_eq!(version_base("v0.5.1"), "0.5.1");
        assert_eq!(version_base("0.5.1"), "0.5.1");
        // The version asset is one stamp token; a trailing newline (or a
        // second line) must not change what parses.
        assert_eq!(
            parse_dev_version_body("0.5.1-dev.42\n").as_deref(),
            Some("0.5.1-dev.42")
        );
        assert_eq!(parse_dev_version_body("garbage\n"), None);
        assert_eq!(parse_dev_version_body("  \n"), None);
        assert_eq!(parse_dev_version_body("v0.5.1\n"), None);
    }

    #[test]
    fn decide_dev_offers_newer_dev_under_the_dev_tag() {
        // A stable build that opts into Dev is offered the next stamp,
        // assets under the fixed `dev` tag (not under the stamp), keyed
        // for prompt-once on the stamp string itself.
        match decide_dev("0.5.1", Ok("0.5.1-dev.42\n".into()), Ok("v0.5.1".into())) {
            CheckOutcome::Available {
                version,
                assets,
                stable_migration,
                min_agent,
            } => {
                assert_eq!(version, "0.5.1-dev.42");
                assert!(!stable_migration);
                assert_eq!(min_agent, None, "0.5.1-dev.42 predates the break");
                assert_eq!(
                    ebbtop_core::update::release_asset_url(&assets, "ebbtop.exe").as_deref(),
                    Some("https://github.com/Ebbwater/ebbtop/releases/download/dev/ebbtop.exe")
                );
                assert_eq!(
                    ebbtop_core::update::release_asset_url(&assets, INSTALL_PS1_ASSET).as_deref(),
                    Some(release_download_url(DEV_TAG, INSTALL_PS1_ASSET).as_str())
                );
            }
            other => panic!("expected Available, got {other:?}"),
        }
        // An older dev build offered the next counter: still a Dev offer,
        // because the stable fetched here predates its base (no migration).
        match decide_dev(
            "0.5.1-dev.41",
            Ok("0.5.1-dev.42".into()),
            Ok("v0.5.0".into()),
        ) {
            CheckOutcome::Available {
                version,
                stable_migration,
                ..
            } => {
                assert_eq!(version, "0.5.1-dev.42");
                assert!(!stable_migration);
            }
            other => panic!("expected Available, got {other:?}"),
        }
    }

    #[test]
    fn decide_dev_migrates_to_stable_at_or_above_the_dev_base() {
        // Equal bases: stable 0.5.1 is what 0.5.1-dev.42 was based on.
        // The plain compare ranks the dev build higher, yet the stable is
        // offered (the migration exception), under the stable tag.
        match decide_dev(
            "0.5.1-dev.42",
            Ok("0.5.1-dev.42".into()),
            Ok("v0.5.1".into()),
        ) {
            CheckOutcome::Available {
                version,
                assets,
                stable_migration,
                min_agent,
            } => {
                assert_eq!(version, "v0.5.1");
                assert!(stable_migration);
                assert_eq!(min_agent, None, "v0.5.1 predates the break");
                assert_eq!(
                    ebbtop_core::update::release_asset_url(&assets, "ebbtop.exe").as_deref(),
                    Some("https://github.com/Ebbwater/ebbtop/releases/download/v0.5.1/ebbtop.exe")
                );
            }
            other => panic!("expected migration Available, got {other:?}"),
        }
        // Migration outranks even a newer Dev stamp (pinned precedence):
        // surfacing the stable the dev build was based on is the exit.
        match decide_dev(
            "0.5.1-dev.42",
            Ok("0.5.1-dev.43".into()),
            Ok("v0.5.1".into()),
        ) {
            CheckOutcome::Available {
                version,
                stable_migration,
                ..
            } => {
                assert_eq!(version, "v0.5.1");
                assert!(stable_migration);
            }
            other => panic!("expected migration Available, got {other:?}"),
        }
        // A stable above the dev base migrates too (and is newer anyway).
        match decide_dev(
            "0.5.1-dev.42",
            Ok("0.5.1-dev.42".into()),
            Ok("v0.5.2".into()),
        ) {
            CheckOutcome::Available {
                version,
                stable_migration,
                ..
            } => {
                assert_eq!(version, "v0.5.2");
                assert!(stable_migration);
            }
            other => panic!("expected migration Available, got {other:?}"),
        }
    }

    #[test]
    fn decide_dev_never_migrates_below_the_dev_base_or_for_stable_builds() {
        // The other direction: stable 0.5.0 has a base below the running
        // dev build's base, so offering it would be a downgrade. No dev
        // offer either (stamp unchanged): up to date at the fetched stamp.
        assert_eq!(
            decide_dev(
                "0.5.1-dev.42",
                Ok("0.5.1-dev.42".into()),
                Ok("v0.5.0".into()),
            ),
            CheckOutcome::UpToDate {
                version: "0.5.1-dev.42".into()
            }
        );
        // A prerelease-shaped "stable" tag is outside the stable domain
        // and never migrates, even with a higher base.
        assert_eq!(
            decide_dev(
                "0.5.1-dev.42",
                Ok("0.5.1-dev.42".into()),
                Ok("v0.5.2-beta".into()),
            ),
            CheckOutcome::UpToDate {
                version: "0.5.1-dev.42".into()
            }
        );
        // A stable build on the Dev channel has nothing to migrate: the
        // same-version stable is not re-offered to it. Dev counter 0
        // compares equal to its base, so nothing is offered at all.
        assert_eq!(
            decide_dev("0.5.1", Ok("0.5.1-dev.0".into()), Ok("v0.5.1".into())),
            CheckOutcome::UpToDate {
                version: "0.5.1-dev.0".into()
            }
        );
    }

    #[test]
    fn decide_dev_refuses_downgrades_on_both_inputs() {
        // Older Dev stamp than the running Dev build: never offered.
        assert_eq!(
            decide_dev(
                "0.5.1-dev.42",
                Ok("0.5.1-dev.41".into()),
                Ok("v0.5.0".into()),
            ),
            CheckOutcome::UpToDate {
                version: "0.5.1-dev.41".into()
            }
        );
        // A stable build ahead of the whole Dev line is not sent backwards
        // to an older dev stamp, and the equal stable is not an offer.
        assert_eq!(
            decide_dev("0.6.0", Ok("0.5.1-dev.99".into()), Ok("v0.6.0".into()),),
            CheckOutcome::UpToDate {
                version: "0.5.1-dev.99".into()
            }
        );
    }

    #[test]
    fn decide_dev_failure_is_the_quiet_detail_free_string() {
        // A failed Dev fetch fails the whole check with the fetcher's one
        // string, even when the stable fetch succeeded: identical to the
        // stable channel's failure behaviour, nothing newer surfaced.
        assert_eq!(
            decide_dev(
                "0.5.1",
                Err("update check unavailable".into()),
                Ok("v9.9.9".into()),
            ),
            CheckOutcome::Failed("update check unavailable".into())
        );
        // A body with no Dev-shaped stamp is unusable, like the stable
        // decide's empty tag.
        for body in ["", "  \n", "hello\n", "v0.9.9\n"] {
            assert_eq!(
                decide_dev("0.5.1", Ok(body.into()), Ok("v0.5.1".into())),
                CheckOutcome::Failed("no release tag".into()),
                "body {body:?}"
            );
        }
        // A failed stable fetch only disables migration: a proven newer
        // Dev stamp is still offered, and with no newer stamp the check
        // is simply up to date. Quiet either way.
        match decide_dev(
            "0.5.1",
            Ok("0.5.1-dev.42".into()),
            Err("update check unavailable".into()),
        ) {
            CheckOutcome::Available {
                version,
                stable_migration,
                ..
            } => {
                assert_eq!(version, "0.5.1-dev.42");
                assert!(!stable_migration);
            }
            other => panic!("expected Available, got {other:?}"),
        }
        assert_eq!(
            decide_dev(
                "0.5.1-dev.42",
                Ok("0.5.1-dev.42".into()),
                Err("update check unavailable".into()),
            ),
            CheckOutcome::UpToDate {
                version: "0.5.1-dev.42".into()
            }
        );
    }

    #[test]
    fn dev_check_prompts_once_per_stamp_and_keeps_the_cadence() {
        let mut c = UpdateCheck::with_interval(Duration::from_secs(60));
        c.start_dev(|| Ok("0.9.9-dev.7\n".into()), || Ok("v0.0.1".into()));
        assert!(poll_settled(&mut c), "finished dev check transitions");
        assert!(
            matches!(c.status(), UpdateStatus::Available { version, stable_migration: false, .. } if version == "0.9.9-dev.7"),
            "got {:?}",
            c.status()
        );
        assert!(c.should_prompt(), "fresh dev stamp prompts");
        assert!(!c.due(), "just checked: shared 24 h cadence state");
        c.mark_notified();
        assert!(!c.should_prompt(), "prompted stamp stays quiet");
        c.accept();
        assert!(
            matches!(
                c.status(),
                UpdateStatus::Accepted {
                    stable_migration: false,
                    ..
                }
            ),
            "got {:?}",
            c.status()
        );
        // The next stamp re-prompts (prompt-once keys on the stamp string).
        c.start_dev(|| Ok("0.9.9-dev.8".into()), || Ok("v0.0.1".into()));
        assert!(poll_settled(&mut c));
        assert!(c.should_prompt(), "newer stamp re-prompts");
    }

    #[test]
    fn dev_check_failure_short_circuits_the_stable_fetch() {
        use std::sync::atomic::{AtomicBool, Ordering as AtomicOrdering};
        static STABLE_FETCHED: AtomicBool = AtomicBool::new(false);
        STABLE_FETCHED.store(false, AtomicOrdering::Relaxed);
        let mut c = UpdateCheck::with_interval(Duration::from_secs(60));
        c.start_dev(
            || Err("update check unavailable".to_string()),
            || {
                STABLE_FETCHED.store(true, AtomicOrdering::Relaxed);
                Ok("v9.9.9".to_string())
            },
        );
        assert!(poll_settled(&mut c), "finished dev check transitions");
        assert_eq!(
            c.status(),
            &UpdateStatus::Failed("update check unavailable".into())
        );
        assert!(
            !STABLE_FETCHED.load(AtomicOrdering::Relaxed),
            "a failed dev fetch must not consult the stable endpoint"
        );
        assert!(!c.should_prompt(), "a failed dev check prompts nothing");
    }

    #[test]
    fn accept_carries_the_migration_flag() {
        let mut c = UpdateCheck::new();
        c.status = UpdateStatus::Available {
            version: "v0.5.1".into(),
            assets: Vec::new(),
            stable_migration: true,
            min_agent: Some("0.5.3".into()),
        };
        c.accept();
        assert!(
            matches!(c.status(), UpdateStatus::Accepted { version, stable_migration: true, min_agent: Some(m), .. } if version == "v0.5.1" && m == "0.5.3"),
            "got {:?}",
            c.status()
        );
    }

    #[test]
    fn download_job_reaches_ready() {
        let mut routes = std::collections::HashMap::new();
        routes.insert("/pkg.bin".to_string(), FIXTURE_BYTES.to_vec());
        routes.insert(
            "/SHA256SUMS".to_string(),
            format!("{FIXTURE_SHA256}  pkg.bin\n").into_bytes(),
        );
        let base = loopback_server(routes, None, 2);
        let dir = scratch_dir("job-ready");
        let dest = dir.join("pkg.bin");
        let mut c = UpdateCheck::new();
        c.start_download(
            "v9.9.9".into(),
            format!("{base}/pkg.bin"),
            format!("{base}/SHA256SUMS"),
            "pkg.bin".into(),
            dest.clone(),
            None,
        );
        assert!(matches!(c.status(), UpdateStatus::Downloading { .. }));
        for _ in 0..500 {
            c.poll();
            if matches!(c.status(), UpdateStatus::Ready { .. }) {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        match c.status() {
            UpdateStatus::Ready { version, path } => {
                assert_eq!(version, "v9.9.9");
                assert_eq!(path, &dest);
                assert!(dest.is_file(), "verified file landed");
            }
            other => panic!("expected Ready, got {other:?}"),
        }
    }

    #[test]
    fn download_job_failure_cleans_up() {
        let mut routes = std::collections::HashMap::new();
        routes.insert("/pkg.bin".to_string(), FIXTURE_BYTES.to_vec());
        routes.insert(
            "/SHA256SUMS".to_string(),
            format!("{}  pkg.bin\n", "0".repeat(64)).into_bytes(),
        );
        let base = loopback_server(routes, None, 2);
        let dir = scratch_dir("job-fail");
        let dest = dir.join("pkg.bin");
        let mut c = UpdateCheck::new();
        c.start_download(
            "v9.9.9".into(),
            format!("{base}/pkg.bin"),
            format!("{base}/SHA256SUMS"),
            "pkg.bin".into(),
            dest.clone(),
            None,
        );
        for _ in 0..500 {
            c.poll();
            if matches!(c.status(), UpdateStatus::Failed(_)) {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(
            matches!(c.status(), UpdateStatus::Failed(_)),
            "got {:?}",
            c.status()
        );
        assert!(!dest.exists(), "no file left behind");
        assert!(dir_entries(&dir).is_empty(), "partial removed");
    }

    #[test]
    fn download_extra_helper_lands_with_main() {
        let mut routes = std::collections::HashMap::new();
        routes.insert("/pkg.bin".to_string(), FIXTURE_BYTES.to_vec());
        routes.insert("/helper.ps1".to_string(), FIXTURE_BYTES.to_vec());
        routes.insert(
            "/SHA256SUMS".to_string(),
            format!("{FIXTURE_SHA256}  pkg.bin\n{FIXTURE_SHA256}  helper.ps1\n").into_bytes(),
        );
        // Four hits: sums + file for the helper, then sums + file again
        // for the main asset (each verified download re-fetches SHA256SUMS).
        let base = loopback_server(routes, None, 4);
        let dir = scratch_dir("extra-ok");
        let dest = dir.join("pkg.bin");
        let helper = dir.join("helper.ps1");
        let mut c = UpdateCheck::new();
        c.start_download(
            "v9.9.9".into(),
            format!("{base}/pkg.bin"),
            format!("{base}/SHA256SUMS"),
            "pkg.bin".into(),
            dest.clone(),
            Some(ExtraDownload {
                url: format!("{base}/helper.ps1"),
                sums_url: format!("{base}/SHA256SUMS"),
                asset: "helper.ps1".into(),
                dest: helper.clone(),
            }),
        );
        for _ in 0..500 {
            c.poll();
            if matches!(c.status(), UpdateStatus::Ready { .. }) {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(
            matches!(c.status(), UpdateStatus::Ready { .. }),
            "got {:?}",
            c.status()
        );
        assert_eq!(std::fs::read(&dest).expect("main asset"), FIXTURE_BYTES);
        assert_eq!(std::fs::read(&helper).expect("helper asset"), FIXTURE_BYTES);
    }

    #[test]
    fn download_extra_failure_leaves_nothing() {
        let mut routes = std::collections::HashMap::new();
        routes.insert("/pkg.bin".to_string(), FIXTURE_BYTES.to_vec());
        routes.insert("/helper.ps1".to_string(), FIXTURE_BYTES.to_vec());
        routes.insert(
            "/SHA256SUMS".to_string(),
            format!(
                "{FIXTURE_SHA256}  pkg.bin\n{}  helper.ps1\n",
                "0".repeat(64)
            )
            .into_bytes(),
        );
        let base = loopback_server(routes, None, 2);
        let dir = scratch_dir("extra-bad");
        let dest = dir.join("pkg.bin");
        let mut c = UpdateCheck::new();
        c.start_download(
            "v9.9.9".into(),
            format!("{base}/pkg.bin"),
            format!("{base}/SHA256SUMS"),
            "pkg.bin".into(),
            dest,
            Some(ExtraDownload {
                url: format!("{base}/helper.ps1"),
                sums_url: format!("{base}/SHA256SUMS"),
                asset: "helper.ps1".into(),
                dest: dir.join("helper.ps1"),
            }),
        );
        for _ in 0..500 {
            c.poll();
            if matches!(c.status(), UpdateStatus::Failed(_)) {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(
            matches!(c.status(), UpdateStatus::Failed(_)),
            "got {:?}",
            c.status()
        );
        assert!(
            dir_entries(&dir).is_empty(),
            "no file or partial left behind"
        );
    }

    #[test]
    fn windows_installer_extra_resolves_script_url() {
        let assets = vec![
            ReleaseAsset {
                name: "ebbtop.exe".into(),
                url: "http://x/e".into(),
            },
            ReleaseAsset {
                name: "SHA256SUMS".into(),
                url: "http://x/s".into(),
            },
            ReleaseAsset {
                name: INSTALL_PS1_ASSET.into(),
                url: "http://x/i".into(),
            },
        ];
        let extra = windows_installer_extra("v0.3.0", &assets, "http://x/s")
            .expect("release carries the installer script");
        assert_eq!(extra.url, "http://x/i");
        assert_eq!(extra.sums_url, "http://x/s");
        assert_eq!(extra.asset, INSTALL_PS1_ASSET);
        assert_eq!(extra.dest, windows_installer_dest("v0.3.0"));
    }

    #[test]
    fn windows_installer_extra_missing_script_is_none() {
        let assets = vec![
            ReleaseAsset {
                name: "ebbtop.exe".into(),
                url: "http://x/e".into(),
            },
            ReleaseAsset {
                name: "SHA256SUMS".into(),
                url: "http://x/s".into(),
            },
        ];
        assert!(windows_installer_extra("v0.3.0", &assets, "http://x/s").is_none());
    }

    #[test]
    fn windows_installer_dest_names_versioned_script() {
        let p = windows_installer_dest("v0.3.0");
        assert_eq!(p.file_name().unwrap(), "ebbtop-update-v0.3.0-install.ps1");
        assert_eq!(
            p.parent(),
            download_dest_path("v0.3.0", "ebbtop.exe").parent(),
            "installer sits next to the exe download"
        );
    }

    #[test]
    fn download_dest_names_version_and_asset() {
        let p = download_dest_path("v0.3.0", "ebbtop.exe");
        assert_eq!(p.file_name().unwrap(), "ebbtop-update-v0.3.0-ebbtop.exe");
        let evil = download_dest_path("../../etc/passwd", "ebbtop.exe");
        let name = evil.file_name().unwrap().to_string_lossy();
        assert!(!name.contains('/'), "sanitized: {name}");
    }

    #[test]
    fn app_bundle_dir_finds_dot_app() {
        let exe = std::path::Path::new("/Applications/EbbTop.app/Contents/MacOS/ebbtop");
        assert_eq!(
            app_bundle_dir(exe).as_deref(),
            Some(std::path::Path::new("/Applications/EbbTop.app"))
        );
        assert_eq!(
            app_bundle_dir(std::path::Path::new("/usr/local/bin/ebbtop")),
            None
        );
    }

    #[test]
    fn check_is_due_until_interval_passes() {
        let mut c = UpdateCheck::with_interval(Duration::from_secs(60));
        assert!(c.due(), "never checked: due");
        c.start(|| Ok("v99.9.9".into()));
        assert!(!c.due(), "running check: not due");
        assert!(poll_settled(&mut c), "finished check transitions");
        assert!(
            matches!(c.status(), UpdateStatus::Available { version, .. } if version == "v99.9.9"),
            "got {:?}",
            c.status()
        );
        assert!(!c.due(), "just checked: not due");
    }

    #[test]
    fn failed_check_still_retries_next_interval() {
        let mut c = UpdateCheck::with_interval(Duration::from_secs(60));
        c.start(|| Err("offline".into()));
        assert!(poll_settled(&mut c), "finished check transitions");
        assert_eq!(c.status(), &UpdateStatus::Failed("offline".into()));
    }

    #[test]
    fn prompt_once_per_version_until_newer() {
        let mut c = UpdateCheck::with_interval(Duration::from_secs(60));
        // Tags well above this build's own version: the point of the test is the
        // once-per-version prompt, and a tag equal to the release version (as
        // v0.3.0 became when the workspace was bumped to 0.3.0) is not newer.
        c.start(|| Ok("v99.9.8".into()));
        assert!(poll_settled(&mut c));
        assert!(c.should_prompt(), "fresh available version prompts");
        c.mark_notified();
        assert!(!c.should_prompt(), "prompted version stays quiet");
        c.decline();
        assert!(!c.should_prompt(), "declined version stays quiet");
        // A newer tag re-prompts even after a decline.
        c.start(|| Ok("v99.9.9".into()));
        assert!(poll_settled(&mut c));
        assert!(c.should_prompt(), "newer version re-prompts");
    }

    #[test]
    fn accept_records_version_for_download() {
        let mut c = UpdateCheck::with_interval(Duration::from_secs(60));
        c.start(|| Ok("v99.1.0".into()));
        assert!(poll_settled(&mut c));
        c.accept();
        assert!(
            matches!(c.status(), UpdateStatus::Accepted { version, .. } if version == "v99.1.0"),
            "got {:?}",
            c.status()
        );
        assert!(!c.should_prompt(), "accepted version does not prompt");
    }

    // --- Verified download (spec section 2) ---

    /// Body bytes for the download fixtures. The expected digest below is
    /// the well-known SHA-256 of `"abc"`, independent of this crate.
    const FIXTURE_BYTES: &[u8] = b"abc";
    const FIXTURE_SHA256: &str = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";

    /// Minimal loopback HTTP server for download tests: `routes` maps a
    /// request path to its canned body. When `cut` names a path, that path
    /// instead advertises the full length but sends only `cut.1` bytes and
    /// drops the connection (mid-stream abort). Serves `hits` requests on a
    /// spawned thread, then exits. Query strings are ignored when matching.
    fn loopback_server(
        routes: std::collections::HashMap<String, Vec<u8>>,
        cut: Option<(String, usize)>,
        hits: usize,
    ) -> String {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        let addr = listener.local_addr().expect("loopback addr");
        std::thread::spawn(move || {
            for _ in 0..hits {
                let Ok((mut stream, _)) = listener.accept() else {
                    break;
                };
                let mut buf = vec![0u8; 8192];
                let n = stream.read(&mut buf).unwrap_or(0);
                let head = String::from_utf8_lossy(&buf[..n]).into_owned();
                let raw = head.split_whitespace().nth(1).unwrap_or("/");
                let path = raw.split('?').next().unwrap_or("/").to_string();
                if let Some((ref cut_path, at)) = cut
                    && *cut_path == path
                {
                    let full = routes.get(&path).cloned().unwrap_or_default();
                    let end = at.min(full.len());
                    let _ = write!(
                        stream,
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        full.len()
                    );
                    let _ = stream.write_all(&full[..end]);
                    let _ = stream.flush();
                    // Drop the connection mid-body: truncation, not a page.
                    continue;
                }
                match routes.get(&path) {
                    Some(body) => {
                        let _ = write!(
                            stream,
                            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            body.len()
                        );
                        let _ = stream.write_all(body);
                    }
                    None => {
                        let _ = stream.write_all(
                            b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                        );
                    }
                }
            }
        });
        format!("http://{addr}")
    }

    /// Fresh scratch dir per test so parallel tests never share a file.
    fn scratch_dir(name: &str) -> std::path::PathBuf {
        let dir =
            std::env::temp_dir().join(format!("ebbtop-update-test-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("scratch dir");
        dir
    }

    /// Entries (file names) currently in `dir`.
    fn dir_entries(dir: &std::path::Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(dir)
            .expect("read scratch dir")
            .map(|e| {
                e.expect("dir entry")
                    .file_name()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
        names.sort();
        names
    }

    #[test]
    fn download_verifies_good_file() {
        let mut routes = std::collections::HashMap::new();
        routes.insert("/ebbtop.exe".to_string(), FIXTURE_BYTES.to_vec());
        routes.insert(
            "/SHA256SUMS".to_string(),
            format!("{FIXTURE_SHA256}  ebbtop.exe\n").into_bytes(),
        );
        let base = loopback_server(routes, None, 2);
        let dir = scratch_dir("good");
        let dest = dir.join("ebbtop.exe");
        let (tx, rx) = mpsc::channel();
        download_verified(
            &format!("{base}/ebbtop.exe"),
            &format!("{base}/SHA256SUMS"),
            "ebbtop.exe",
            &dest,
            &tx,
        )
        .expect("good download verifies");
        assert_eq!(
            std::fs::read(&dest).expect("read back download"),
            FIXTURE_BYTES
        );
        assert_eq!(dir_entries(&dir), vec!["ebbtop.exe"], "no temp left behind");
        let progress: Vec<u64> = rx.try_iter().collect();
        assert!(!progress.is_empty(), "progress reported during download");
        assert_eq!(*progress.last().unwrap(), FIXTURE_BYTES.len() as u64);
    }

    #[test]
    fn download_rejects_bad_hash() {
        let mut routes = std::collections::HashMap::new();
        routes.insert("/ebbtop.exe".to_string(), FIXTURE_BYTES.to_vec());
        routes.insert(
            "/SHA256SUMS".to_string(),
            format!("{}  ebbtop.exe\n", "0".repeat(64)).into_bytes(),
        );
        let base = loopback_server(routes, None, 2);
        let dir = scratch_dir("badsums");
        let dest = dir.join("ebbtop.exe");
        let (tx, _rx) = mpsc::channel();
        // A token-looking query rides along to prove errors never carry it.
        let err = download_verified(
            &format!("{base}/ebbtop.exe?token=s3cr3t"),
            &format!("{base}/SHA256SUMS?token=s3cr3t"),
            "ebbtop.exe",
            &dest,
            &tx,
        )
        .expect_err("tampered sums must fail");
        assert!(!err.contains("s3cr3t"), "error leaked token: {err}");
        assert!(
            dir_entries(&dir).is_empty(),
            "no file or partial left behind"
        );
    }

    // --- Windows apply and restart (spec section 3, Windows) ---

    #[test]
    fn windows_apply_argv_preserves_autostart_flag() {
        let ps1 = std::path::Path::new("C:\\Tools\\install.ps1");
        let exe = std::path::Path::new("C:\\Temp\\ebbtop.exe");
        assert_eq!(
            windows_apply_argv(ps1, exe, true),
            [
                "powershell",
                "-ExecutionPolicy",
                "Bypass",
                "-File",
                "C:\\Tools\\install.ps1",
                "-Exe",
                "C:\\Temp\\ebbtop.exe",
                "-Autostart"
            ]
            .map(String::from)
            .to_vec()
        );
        assert_eq!(
            windows_apply_argv(ps1, exe, false),
            [
                "powershell",
                "-ExecutionPolicy",
                "Bypass",
                "-File",
                "C:\\Tools\\install.ps1",
                "-Exe",
                "C:\\Temp\\ebbtop.exe"
            ]
            .map(String::from)
            .to_vec()
        );
    }

    #[test]
    fn startup_shortcut_path_points_at_startup_folder() {
        let dir = std::path::Path::new("/cfg");
        assert_eq!(
            startup_shortcut_path(dir),
            std::path::PathBuf::from(
                "/cfg/Microsoft/Windows/Start Menu/Programs/Startup/EbbTop.lnk"
            )
        );
    }

    #[test]
    fn autostart_detected_from_shortcut_presence() {
        let dir = scratch_dir("autostart");
        assert!(!autostart_enabled_in(&dir), "no shortcut yet");
        let startup = dir
            .join("Microsoft")
            .join("Windows")
            .join("Start Menu")
            .join("Programs")
            .join("Startup");
        std::fs::create_dir_all(&startup).expect("startup dir");
        std::fs::write(startup.join("EbbTop.lnk"), "link").expect("shortcut file");
        assert!(autostart_enabled_in(&dir), "shortcut present");
    }

    #[test]
    fn apply_windows_refuses_missing_files_before_spawning() {
        let dir = scratch_dir("applymissing");
        let err = apply_update_windows(&dir.join("ebbtop.exe"), &dir.join("install.ps1"))
            .expect_err("missing files must fail before any spawn");
        assert!(
            err.contains("ebbtop.exe") || err.contains("install.ps1"),
            "error names the missing file: {err}"
        );
    }

    // --- macOS staged bundle update (spec section 3, macOS) ---

    #[test]
    fn macos_backup_path_appends_bak() {
        let app = std::path::Path::new("/Applications/EbbTop.app");
        assert_eq!(
            macos_backup_path(app),
            std::path::PathBuf::from("/Applications/EbbTop.app.bak")
        );
    }

    #[test]
    fn macos_stage_dir_sits_alongside_bundle() {
        let app = std::path::Path::new("/Applications/EbbTop.app");
        assert_eq!(
            macos_stage_dir(app),
            std::path::PathBuf::from("/Applications/.ebbtop-update-stage")
        );
    }

    #[test]
    fn macos_unzip_argv_extracts_zip_to_stage_dir() {
        let zip = std::path::Path::new("/tmp/EbbTop.app.zip");
        let stage = std::path::Path::new("/Applications/.ebbtop-update-stage");
        assert_eq!(
            macos_unzip_argv(zip, stage),
            [
                "unzip",
                "-o",
                "-q",
                "/tmp/EbbTop.app.zip",
                "-d",
                "/Applications/.ebbtop-update-stage"
            ]
            .map(String::from)
            .to_vec()
        );
    }

    #[test]
    fn macos_relaunch_argv_opens_bundle() {
        let app = std::path::Path::new("/Applications/EbbTop.app");
        assert_eq!(
            macos_relaunch_argv(app),
            ["open", "/Applications/EbbTop.app"]
                .map(String::from)
                .to_vec()
        );
    }

    #[test]
    fn apply_macos_refuses_missing_files_before_spawning() {
        let dir = scratch_dir("applymacosmissing");
        let err = apply_update_macos(&dir.join("EbbTop.app.zip"), &dir.join("EbbTop.app"))
            .expect_err("missing files must fail before any spawn");
        assert!(
            err.contains("EbbTop.app.zip") || err.contains("EbbTop.app"),
            "error names the missing file: {err}"
        );
    }

    #[test]
    fn download_abort_removes_partial() {
        let mut routes = std::collections::HashMap::new();
        routes.insert("/ebbtop.exe".to_string(), FIXTURE_BYTES.to_vec());
        routes.insert(
            "/SHA256SUMS".to_string(),
            format!("{FIXTURE_SHA256}  ebbtop.exe\n").into_bytes(),
        );
        // Sums fetch succeeds (1 hit); the asset stream drops after 1 byte.
        let base = loopback_server(routes, Some(("/ebbtop.exe".to_string(), 1)), 2);
        let dir = scratch_dir("abort");
        let dest = dir.join("ebbtop.exe");
        let (tx, _rx) = mpsc::channel();
        download_verified(
            &format!("{base}/ebbtop.exe"),
            &format!("{base}/SHA256SUMS"),
            "ebbtop.exe",
            &dest,
            &tx,
        )
        .expect_err("truncated download must fail");
        assert!(dir_entries(&dir).is_empty(), "partial download removed");
    }

    /// C1: the bytes handed to the request verifier are the bytes the one
    /// hasher checked. The buffer path writes nothing to disk, so it cannot be
    /// a second, unchecked read of a pathname.
    #[test]
    fn the_verified_buffer_is_the_hashed_bytes() {
        let mut routes = std::collections::HashMap::new();
        routes.insert("/ebbtop.exe".to_string(), FIXTURE_BYTES.to_vec());
        routes.insert(
            "/SHA256SUMS".to_string(),
            format!("{FIXTURE_SHA256}  ebbtop.exe\n").into_bytes(),
        );
        let base = loopback_server(routes, None, 2);
        let (tx, _rx) = mpsc::channel();
        let (bytes, digest) = download_verified_buffer(
            &format!("{base}/ebbtop.exe"),
            &format!("{base}/SHA256SUMS"),
            "ebbtop.exe",
            &tx,
        )
        .expect("verified buffer");
        assert_eq!(
            bytes, FIXTURE_BYTES,
            "returned buffer differs from the body"
        );
        assert_eq!(digest, FIXTURE_SHA256, "digest is not the verified one");
    }

    /// C1: a planted file at the old predictable `<dest>.tmp` name cannot be
    /// picked up, truncated, or renamed into the destination: the temp this
    /// download uses is a fresh exclusively-created name of its own.
    #[test]
    fn the_download_temp_never_reuses_a_planted_predictable_path() {
        let mut routes = std::collections::HashMap::new();
        routes.insert("/ebbtop.exe".to_string(), FIXTURE_BYTES.to_vec());
        routes.insert(
            "/SHA256SUMS".to_string(),
            format!("{FIXTURE_SHA256}  ebbtop.exe\n").into_bytes(),
        );
        let base = loopback_server(routes, None, 2);
        let dir = scratch_dir("planted");
        let dest = dir.join("ebbtop.exe");
        let planted = dir.join("ebbtop.exe.tmp");
        std::fs::write(&planted, b"ATTACKER-BYTES").expect("plant the old temp path");
        let (tx, _rx) = mpsc::channel();
        download_verified(
            &format!("{base}/ebbtop.exe"),
            &format!("{base}/SHA256SUMS"),
            "ebbtop.exe",
            &dest,
            &tx,
        )
        .expect("good download verifies");
        assert_eq!(std::fs::read(&dest).expect("dest"), FIXTURE_BYTES);
        assert_eq!(
            std::fs::read(&planted).expect("planted file"),
            b"ATTACKER-BYTES",
            "the planted path was opened or rewritten"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
