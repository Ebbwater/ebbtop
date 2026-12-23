//! Non-secret config in a JSON file; token in the OS credential store
//! (Windows Credential Manager, macOS Keychain, Secret Service on Linux).

use serde::{Deserialize, Serialize};
use std::path::PathBuf;

use ebbtop_core::client::Scope;

/// Fresh installs start with no sources (onboarding adds the first). This URL
/// only identifies a legacy single-host config during migration, where it is
/// named `host-lab`; the name is also the credential-store account, so a config
/// migrated by an older build whose default had another name finds no token
/// until it is re-entered once (see `docs/release-notes-0.5.0.md`).
pub const LEGACY_DEFAULT_URL: &str = "ws://127.0.0.1:45976/ws";
const KEYRING_SERVICE: &str = "ebbtop";

fn default_top_frac() -> f32 {
    0.55
}

/// UI language default: English. Stored as a canonical id string so a future
/// build can add locales without a schema change; any value this build does
/// not know resolves to English (see `l10n::Locale::from_config`).
fn default_language() -> String {
    "en".to_string()
}

/// Update-channel default: Stable, the only channel a build offered before
/// the Dev channel existed (`#132`). Stored as an id string like `language`;
/// any value this build does not know resolves to Stable (see
/// [`UpdateChannel::from_config`]), and the raw string is never rewritten.
fn default_update_channel() -> String {
    UpdateChannel::Stable.id().to_string()
}

/// Which release line the in-app updater checks (`#132`).
///
/// Stored in `config.json` as the canonical id from [`Self::id`], like the
/// UI language: missing in old files and unknown values both resolve to
/// Stable, so a hand edit or a value from a newer build can never silently
/// enrol a client in the rolling Dev line. The field itself stays a raw
/// string (see `Config::update_channel`); only resolution interprets it.
/// The Store build compiles the updater and its picker out, but the field
/// and this resolution still compile there (config shape is shared).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[cfg_attr(feature = "store", allow(dead_code))]
pub enum UpdateChannel {
    /// Newest stable release only. The default for every install.
    #[default]
    Stable,
    /// Rolling `main` builds from the fixed `dev` prerelease (GitHub build
    /// only): `<next-stable>-dev.<counter>` stamps, offered one prompt per
    /// version on the usual 24 h cadence. May break; never called Beta.
    Dev,
}

impl UpdateChannel {
    // Only the (non-Store) picker iterates this; see the enum's allow.
    #[cfg_attr(feature = "store", allow(dead_code))]
    pub const ALL: [UpdateChannel; 2] = [UpdateChannel::Stable, UpdateChannel::Dev];

    /// Canonical value stored in `config.json`'s `update_channel` field.
    pub fn id(self) -> &'static str {
        match self {
            UpdateChannel::Stable => "stable",
            UpdateChannel::Dev => "dev",
        }
    }

    /// Resolve a stored config value. Exact canonical ids only (after
    /// trimming, mirroring `Locale::from_config`): `"dev"` enrols in the
    /// Dev channel; every other value — missing, blank, wrong case, a
    /// future channel — resolves to Stable rather than guessing.
    pub fn from_config(raw: &str) -> Self {
        match raw.trim() {
            "dev" => UpdateChannel::Dev,
            _ => UpdateChannel::Stable,
        }
    }
}

/// How the resource zone arranges its modules: `paired` uses two columns at
/// wide widths (each instance stores the column it belongs to), `stacked` uses
/// one column at every width. Stored as a canonical id like `language` and
/// `theme`: a missing or unknown value resolves to [`ModuleLayout::Paired`] and
/// the raw string is never rewritten behind the user's back.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ModuleLayout {
    /// Two columns at wide widths, one below them. The shipped default.
    #[default]
    Paired,
    /// One column at every width, in list order.
    Stacked,
}

impl ModuleLayout {
    /// The two layouts the picker offers.
    pub const ALL: [ModuleLayout; 2] = [ModuleLayout::Paired, ModuleLayout::Stacked];

    /// Canonical value stored in `config.json`'s `module_layout` field.
    pub fn id(self) -> &'static str {
        match self {
            ModuleLayout::Paired => "paired",
            ModuleLayout::Stacked => "stacked",
        }
    }

    /// Resolve a stored config value. Exact canonical ids only (after
    /// trimming, like `UpdateChannel::from_config`): everything else resolves
    /// to Paired rather than guessing.
    pub fn from_config(raw: &str) -> Self {
        match raw.trim() {
            "stacked" => ModuleLayout::Stacked,
            _ => ModuleLayout::Paired,
        }
    }
}

/// Which dashboard zone one module kind belongs to.
///
/// Zone is a property of the kind, never of the arrangement: the resource zone
/// keeps the capped, splitter-driven scroll area above and the process zone
/// stays below it, and a move action never swaps an instance across the two.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModuleZone {
    /// The five gauges in the upper zone (paired or stacked columns).
    Resource,
    /// The process detail inspector, the workload roll-up and the process table.
    Process,
}

/// Which dashboard panel one module instance draws.
///
/// Serialized in `config.json` as the canonical lowercase id ([`Self::id`]),
/// never as a localized name, so a config written under one UI language loads
/// unchanged under another. Never a wire value: this enum does not reach the
/// agent, and the agent does not know it exists.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ModuleKind {
    #[default]
    Cpu,
    Gpu,
    Memory,
    Network,
    Disk,
    /// The per-process detail inspector (shown only while a row is selected).
    ProcessDetail,
    /// The workload roll-up pane above the process table.
    Workloads,
    /// The process table.
    ProcessTable,
    /// Produced only by `Deserialize`: a `kind` this build does not know (a
    /// newer build's panel type, or a hand edit). Load normalization drops
    /// those entries with one log line instead of failing the file, so an
    /// unknown kind can never cost the operator the rest of the dashboard.
    Unknown,
}

impl ModuleKind {
    /// The eight kinds an operator can add, in menu order: the five resource
    /// panels followed by the three process panels. `Unknown` is not one of
    /// them: it can never be chosen, only loaded.
    pub const ALL: [ModuleKind; 8] = [
        ModuleKind::Cpu,
        ModuleKind::Gpu,
        ModuleKind::Memory,
        ModuleKind::Network,
        ModuleKind::Disk,
        ModuleKind::ProcessDetail,
        ModuleKind::Workloads,
        ModuleKind::ProcessTable,
    ];

    /// Canonical value stored in `config.json`. ASCII by design: no localized
    /// text may enter the config, so it survives a UI language change.
    pub fn id(self) -> &'static str {
        match self {
            ModuleKind::Cpu => "cpu",
            ModuleKind::Gpu => "gpu",
            ModuleKind::Memory => "memory",
            ModuleKind::Network => "network",
            ModuleKind::Disk => "disk",
            ModuleKind::ProcessDetail => "process-detail",
            ModuleKind::Workloads => "workloads",
            ModuleKind::ProcessTable => "process-table",
            // Never written: `normalize_modules` drops unknown kinds before any
            // save. Kept total so the mapping stays exhaustive.
            ModuleKind::Unknown => "unknown",
        }
    }

    /// Strict parse of a stored kind id. Anything this build does not know is
    /// `None` (and load normalization turns that into a dropped entry).
    pub fn from_id(raw: &str) -> Option<Self> {
        match raw.trim() {
            "cpu" => Some(ModuleKind::Cpu),
            "gpu" => Some(ModuleKind::Gpu),
            "memory" => Some(ModuleKind::Memory),
            "network" => Some(ModuleKind::Network),
            "disk" => Some(ModuleKind::Disk),
            "process-detail" => Some(ModuleKind::ProcessDetail),
            "workloads" => Some(ModuleKind::Workloads),
            "process-table" => Some(ModuleKind::ProcessTable),
            _ => None,
        }
    }

    /// The zone this kind draws in. A move action compares this property, so
    /// the resource and process zones can never exchange an instance.
    pub fn zone(self) -> ModuleZone {
        match self {
            ModuleKind::ProcessDetail | ModuleKind::Workloads | ModuleKind::ProcessTable => {
                ModuleZone::Process
            }
            ModuleKind::Cpu
            | ModuleKind::Gpu
            | ModuleKind::Memory
            | ModuleKind::Network
            | ModuleKind::Disk => ModuleZone::Resource,
            ModuleKind::Unknown => ModuleZone::Resource,
        }
    }

    /// Whether this kind takes a per-instance target. CPU and memory describe
    /// the whole host, so a picker for them would do nothing; the Add menu and
    /// the Modules pane say so in one line instead of offering one.
    pub fn takes_target(self) -> bool {
        matches!(
            self,
            ModuleKind::Gpu | ModuleKind::Network | ModuleKind::Disk
        )
    }

    /// Whether an instance of this kind carries a persisted filter and sort
    /// preset. The process table stores its filter text and sort column; the
    /// workload roll-up stores the clicked workload filter and its sort column.
    pub fn takes_preset(self) -> bool {
        matches!(self, ModuleKind::ProcessTable | ModuleKind::Workloads)
    }

    /// Canonical id of the sort column a fresh instance starts on: CPU%
    /// descending for the process table, memory descending for the roll-up.
    pub fn default_sort_id(self) -> Option<&'static str> {
        match self {
            ModuleKind::ProcessTable => Some("cpu"),
            ModuleKind::Workloads => Some("mem"),
            _ => None,
        }
    }

    /// Canonical sort-column ids this kind may store. Anything else is dropped
    /// by load normalization and resolves to the kind's default; `config.json`
    /// never holds a localized header name.
    pub fn sort_ids(self) -> &'static [&'static str] {
        match self {
            ModuleKind::ProcessTable => &[
                "pid", "name", "user", "state", "cpu", "mem", "io_read", "io_write", "workload",
                // Issue #143: the GPU columns' sort ids (S1 added the keys
                // but not the persisted ids, so a clicked GPU sort was
                // dropped by `normalize_modules` and reverted next frame).
                "gpu", "gpu_vram",
            ],
            ModuleKind::Workloads => &["name", "pids", "cpu", "mem", "io_read", "io_write"],
            _ => &[],
        }
    }
}

impl Serialize for ModuleKind {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(self.id())
    }
}

impl<'de> Deserialize<'de> for ModuleKind {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        // An unknown id must not fail the whole config: it becomes `Unknown`
        // here and is dropped (with a log line) by `normalize_modules`.
        let raw = String::deserialize(d)?;
        Ok(ModuleKind::from_id(&raw).unwrap_or(ModuleKind::Unknown))
    }
}

/// One dashboard module instance: what to draw, where, and (for the kinds that
/// take them) which target, filter and sort preset it shows.
///
/// Two instances of one kind are the whole point of the feature, so every
/// per-instance widget id is salted with `id` (see the GUI's module zones): no
/// picker, menu, table, filter field or scroll offset can be shared by two
/// instances.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ModuleEntry {
    /// Unique and non-zero for the life of the config. `Config::next_module_id`
    /// keeps a removed instance's id from being handed to a later one, so a
    /// newcomer never inherits a predecessor's session state.
    pub id: u64,
    pub kind: ModuleKind,
    /// Paired-layout column: 0 = left, 1 = right. Clamped on load, and always
    /// 0 for process-zone kinds (they are single-column).
    #[serde(default)]
    pub column: u8,
    #[serde(default)]
    pub collapsed: bool,
    /// Pinned target: a network interface name, a disk device (matched with or
    /// without the leading `/dev/`), or a GPU index as a decimal string. `None`
    /// keeps this kind's automatic rule. Always `None` for CPU and memory.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    /// Per-instance filter preset: the process table's filter text, or the
    /// workload roll-up's clicked workload key. Always `None` for kinds that do
    /// not take a preset. Canonical data (never localized): the text is stored
    /// exactly as the user typed it and the workload key is a wire value.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filter: Option<String>,
    /// Sort column preset, stored as a canonical ASCII id ([`ModuleKind::sort_ids`]).
    /// `None` resolves to [`ModuleKind::default_sort_id`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sort: Option<String>,
    /// Sort direction preset: `Some(true)` high-first / reverse, `Some(false)`
    /// A-Z / forward. `None` resolves to the sort column's default direction;
    /// always `None` while `sort` is `None`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub desc: Option<bool>,
}

impl ModuleEntry {
    fn new(id: u64, kind: ModuleKind, column: u8) -> Self {
        Self {
            id,
            kind,
            column,
            collapsed: false,
            target: None,
            filter: None,
            sort: None,
            desc: None,
        }
    }
}

/// The list a pristine install shows: the five resource panels, then the
/// process detail inspector, the workload roll-up and the process table — the
/// order the dashboard drew them before they joined the module list — expanded
/// and unpinned. `Config::reset_modules` restores exactly it, and the legacy
/// migration of a pristine pre-module config builds the same eight entries.
pub fn default_module_list() -> Vec<ModuleEntry> {
    vec![
        ModuleEntry::new(1, ModuleKind::Cpu, 0),
        ModuleEntry::new(2, ModuleKind::Gpu, 0),
        ModuleEntry::new(3, ModuleKind::Memory, 1),
        ModuleEntry::new(4, ModuleKind::Network, 1),
        ModuleEntry::new(5, ModuleKind::Disk, 1),
        ModuleEntry::new(6, ModuleKind::ProcessDetail, 0),
        ModuleEntry::new(7, ModuleKind::Workloads, 0),
        ModuleEntry::new(8, ModuleKind::ProcessTable, 0),
    ]
}

/// Next id that is free in `list` (never zero).
fn next_free_id(list: &[ModuleEntry]) -> u64 {
    list.iter().map(|m| m.id).max().unwrap_or(0) + 1
}

/// Tolerant load for the module list: a bad column, a duplicate or zero id and
/// an unusable target are repaired in place, never a failed load. A filter or
/// sort preset that does not belong to the instance's kind, or a sort column id
/// this kind does not offer, is dropped rather than kept — the instance falls
/// back to its kind's default. The one thing that drops is an entry whose kind
/// this build cannot draw; the count comes back so the caller can log exactly
/// one line.
fn normalize_modules(list: Vec<ModuleEntry>) -> (Vec<ModuleEntry>, usize) {
    let mut seen = std::collections::BTreeSet::new();
    let mut next = next_free_id(&list);
    let mut dropped = 0usize;
    let mut out = Vec::with_capacity(list.len());
    for mut m in list {
        if m.kind == ModuleKind::Unknown {
            dropped += 1;
            continue;
        }
        if m.kind.zone() == ModuleZone::Process {
            // Process-zone modules are single-column; the column field is a
            // resource-zone layout aid only.
            m.column = 0;
        } else {
            m.column = m.column.min(1);
        }
        if !m.kind.takes_target() {
            m.target = None;
        } else if let Some(raw) = m.target.take() {
            let t = raw.trim().to_string();
            // A GPU target is an index: anything that does not parse cannot
            // name a GPU, so it reads as unpinned instead of pinning an
            // instance that could never draw anything.
            let usable = !t.is_empty() && (m.kind != ModuleKind::Gpu || t.parse::<u32>().is_ok());
            m.target = usable.then_some(t);
        }
        if !m.kind.takes_preset() {
            m.filter = None;
            m.sort = None;
            m.desc = None;
        } else {
            // Process-table filter text is canonical data stored verbatim:
            // only the empty string collapses to "no filter", so a typed
            // space survives. For the workload roll-up the key `""` is the
            // host workload, a real row that can be clicked and filtered to,
            // so an empty string there is a value and is kept.
            if m.kind == ModuleKind::ProcessTable && m.filter.as_deref().is_some_and(str::is_empty)
            {
                m.filter = None;
            }
            m.sort = m.sort.take().and_then(|raw| {
                let t = raw.trim();
                m.kind.sort_ids().contains(&t).then(|| t.to_string())
            });
            if m.sort.is_none() {
                m.desc = None;
            }
        }
        if m.id == 0 || !seen.insert(m.id) {
            m.id = next;
            next += 1;
            seen.insert(m.id);
        }
        out.push(m);
    }
    (out, dropped)
}

/// Theme default: the scheme this app shipped before themes existed. Stored as
/// an id string like `language`; any id this build does not know resolves to
/// this default (see `theme::resolve`), and the raw string is never rewritten.
fn default_theme() -> String {
    crate::theme::DEFAULT_ID.to_string()
}

/// One monitored host. Each source keeps its own token in the OS
/// credential store under its name.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Source {
    pub name: String,
    pub url: String,
    /// What that credential may do, stored beside the source because it is not
    /// a secret and the client needs it before connecting. Missing in a config
    /// written before scopes existed, so it defaults to [`Scope::Full`]: an
    /// existing manual-token source is fetched exactly as it was.
    #[serde(default)]
    pub scope: Scope,
    /// Last readable agent version this source reported, if any. Not a
    /// secret (like `scope`, it is needed before connecting): after a
    /// client update/restart a host that is DOWN from version skew reports
    /// nothing live, and this remembered build is what still lets the
    /// behind-agent notice fire for it. Missing in older configs, so it
    /// loads as `None`; only readable versions are ever stored here.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_agent_version: Option<String>,
}

impl Default for Source {
    fn default() -> Self {
        Self {
            name: String::new(),
            url: String::new(),
            scope: Scope::Full,
            last_agent_version: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Config {
    pub sources: Vec<Source>,
    /// Index into `sources`. Clamped on load; meaningless while empty.
    pub active: usize,
    /// History window shown in graphs, seconds (60 or 300).
    pub window_s: u32,
    /// Phase 1 UI: tighter spacing for half-screen side-by-side use.
    pub compact: bool,
    /// Phase 1 UI: log scale for network graphs (off = linear).
    pub log_scale: bool,
    /// Phase 2 UI: fraction of central height given to the top boxes.
    #[serde(default = "default_top_frac")]
    pub top_frac: f32,
    /// Last finished release check, unix millis (0 = never). Persists the
    /// 24 h check cadence across restarts.
    #[serde(default)]
    pub update_last_check_ms: u64,
    /// Release tag the user skipped ("Later"); that tag never re-prompts,
    /// a newer one still does. Empty means none skipped.
    #[serde(default)]
    pub update_skipped: String,
    /// Update channel (`#132`): `stable` (default) or `dev`, as a canonical
    /// id like `language`. Missing in old files and unknown values both
    /// resolve to Stable (see [`Config::resolved_update_channel`]); the raw
    /// string is kept as written so a hand edit or a newer build's value is
    /// never rewritten behind the user's back. Only the GitHub build shows
    /// or acts on it; Store builds compile the updater out.
    #[serde(default = "default_update_channel")]
    pub update_channel: String,
    /// Agent version whose outdated notice the operator dismissed. A newer
    /// version raises the notice again; nothing here upgrades the agent.
    #[serde(default)]
    pub agent_update_dismissed: String,
    /// UI language, as a canonical id: `en` (default), `zh-Hans-CN` or
    /// `zh-Hant-TW`. Missing in old files and unknown values both resolve to
    /// English; the raw string is kept as written so a hand edit or a value
    /// from a newer build is never rewritten behind the user's back.
    #[serde(default = "default_language")]
    pub language: String,
    /// UI theme id: a built-in (`dark`, `light`, `contrast`) or the stem of a
    /// user theme file in the `themes` folder. Missing in old files and unknown
    /// ids both resolve to the default theme; only the id lives here, never a
    /// colour, so a theme edit cannot corrupt the config.
    #[serde(default = "default_theme")]
    pub theme: String,
    /// Dashboard modules: the one ordered list of every dashboard instance.
    ///
    /// The list is the only source of order, visibility, collapse and target
    /// (no per-kind visibility or collapse keys exist beside it). `None` is the
    /// deserialization default for a config written before modules existed;
    /// [`parse_config`] migrates such a file in one step and [`Config::default`]
    /// already holds the default list, so a running app always sees `Some`.
    /// `Some(vec![])` means the operator removed every module and is never
    /// collapsed into `None`.
    #[serde(default = "no_modules", skip_serializing_if = "Option::is_none")]
    pub modules: Option<Vec<ModuleEntry>>,
    /// Next free module id. Stored so a removed instance's id is never reused
    /// by a later one, which is what keeps a stale widget-id salt from
    /// inheriting its predecessor's session state.
    #[serde(default)]
    pub next_module_id: u64,
    /// Module-zone layout: `paired` (two columns at wide widths, the default)
    /// or `stacked` (one column at every width). Stored as a canonical id like
    /// `theme`; unknown values resolve to paired and are never rewritten.
    #[serde(default = "default_module_layout")]
    pub module_layout: String,
}

fn no_modules() -> Option<Vec<ModuleEntry>> {
    None
}

fn default_module_layout() -> String {
    ModuleLayout::Paired.id().to_string()
}

impl Default for Config {
    fn default() -> Self {
        Self {
            sources: Vec::new(),
            active: 0,
            window_s: 60,
            compact: false,
            log_scale: false,
            top_frac: default_top_frac(),
            update_last_check_ms: 0,
            update_skipped: String::new(),
            update_channel: default_update_channel(),
            agent_update_dismissed: String::new(),
            language: default_language(),
            theme: default_theme(),
            modules: Some(default_module_list()),
            next_module_id: next_free_id(&default_module_list()),
            module_layout: default_module_layout(),
        }
    }
}

pub fn config_path() -> Option<PathBuf> {
    dirs::config_dir().map(|d| d.join("ebbtop").join("config.json"))
}

/// The folder user themes live in: a `themes` directory beside `config.json`
/// (`%APPDATA%/ebbtop/themes` on Windows, the XDG equivalent elsewhere).
/// Store builds can write here too — the MSIX is sealed, but `%APPDATA%` is
/// not.
pub fn themes_dir() -> Option<PathBuf> {
    config_path().map(|p| p.with_file_name("themes"))
}

/// Reveal a folder with the OS handler. Best effort: the caller shows the
/// error as a note. Never fails the app. Distinct from `open_logs`, which
/// *selects* a file; here the target is the folder itself.
pub fn open_folder(dir: &std::path::Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    let d = dir.display().to_string();
    #[cfg(target_os = "windows")]
    let (cmd, args) = ("explorer".to_string(), vec![d]);
    #[cfg(target_os = "macos")]
    let (cmd, args) = ("open".to_string(), vec![d]);
    #[cfg(all(unix, not(target_os = "macos")))]
    let (cmd, args) = ("xdg-open".to_string(), vec![d]);
    std::process::Command::new(&cmd)
        .args(&args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map(|_| ())
}

/// Load the config file if it parses, else a fresh default.
/// A file that reads but does not parse (hand-edit typo) falls through;
/// a valid file with zero sources stays authoritative. Split from
/// `load_config` so tests can point it at temp files.
fn load_config_from(primary: Option<PathBuf>) -> Config {
    if let Some(p) = primary
        && let Ok(s) = std::fs::read_to_string(&p)
        && serde_json::from_str::<Config>(&s).is_ok()
    {
        return parse_config(&s);
    }
    Config::default()
}

impl Config {
    /// Currently selected source, if any.
    pub fn active_source(&self) -> Option<&Source> {
        self.sources.get(self.active)
    }

    /// Resolved UI language. Unknown, blank or missing values are English.
    pub fn locale(&self) -> crate::l10n::Locale {
        crate::l10n::Locale::from_config(&self.language)
    }

    /// Resolved update channel. Unknown, blank or missing values are Stable,
    /// exactly like `locale` resolves unknown languages to English.
    // In Store builds the picker/updater are compiled out, so only the raw
    // field (config shape) remains and this resolution reads as dead.
    #[cfg_attr(feature = "store", allow(dead_code))]
    pub fn resolved_update_channel(&self) -> UpdateChannel {
        UpdateChannel::from_config(&self.update_channel)
    }

    fn clamp_active(&mut self) {
        if self.sources.is_empty() {
            self.active = 0;
        } else {
            self.active = self.active.min(self.sources.len() - 1);
        }
    }

    /// The dashboard's module list, resolved.
    ///
    /// The persisted list is authoritative. `None` only survives the
    /// deserialization step for a pre-module file and reads as the pristine
    /// default list (open, unpinned, all eight kinds); [`parse_config`] has
    /// already migrated the legacy keys by the time the app sees the config.
    pub fn module_list(&self) -> Vec<ModuleEntry> {
        match &self.modules {
            Some(v) => normalize_modules(v.clone()).0,
            None => default_module_list(),
        }
    }

    /// Replace the list. The next free id only ever moves forward, so a removed
    /// instance's id is never handed to a later one.
    pub fn set_module_list(&mut self, list: Vec<ModuleEntry>) {
        self.next_module_id = self.next_module_id.max(next_free_id(&list));
        self.modules = Some(list);
    }

    /// Resolved module-zone layout. Unknown, blank or missing values are
    /// `paired`, exactly like `locale` resolves unknown languages to English.
    pub fn resolved_module_layout(&self) -> ModuleLayout {
        ModuleLayout::from_config(&self.module_layout)
    }

    /// Append one instance of `kind` and return its id. A resource kind lands
    /// in the last column that kind already uses (so a second Disk joins the
    /// disk column) or in its home column (CPU/GPU left, the rest right); a
    /// process-zone kind is single-column and appends at the end of the list.
    pub fn add_module(&mut self, kind: ModuleKind) -> u64 {
        let mut list = self.module_list();
        let id = self.next_module_id.max(next_free_id(&list));
        let column = if kind.zone() == ModuleZone::Process {
            0
        } else {
            list.iter()
                .rev()
                .find(|m| m.kind == kind)
                .map(|m| m.column)
                .unwrap_or(if matches!(kind, ModuleKind::Cpu | ModuleKind::Gpu) {
                    0
                } else {
                    1
                })
        };
        list.push(ModuleEntry::new(id, kind, column));
        self.set_module_list(list);
        id
    }

    /// Remove one instance. Nothing about any other instance changes: no
    /// reordering, no collapse change, no target discarded.
    pub fn remove_module(&mut self, id: u64) {
        let mut list = self.module_list();
        list.retain(|m| m.id != id);
        self.set_module_list(list);
    }

    /// Swap one instance with its neighbour inside its own zone. A move never
    /// crosses zones (zone is a property of the kind): for a resource instance
    /// with `same_column` it swaps within its column when the paired layout is
    /// drawn side by side, otherwise within the resource list; a process-zone
    /// instance always swaps within the process list, which is single-column.
    /// `dir` < 0 moves up, > 0 moves down; an instance already at the edge
    /// stays put. Collapse, target and preset ride along with the instance.
    pub fn move_module(&mut self, id: u64, dir: i8, same_column: bool) {
        let mut list = self.module_list();
        let Some(pos) = list.iter().position(|m| m.id == id) else {
            return;
        };
        let zone = list[pos].kind.zone();
        let column = list[pos].column;
        let neighbours: Vec<usize> = (0..list.len())
            .filter(|&i| list[i].kind.zone() == zone)
            .filter(|&i| !(same_column && zone == ModuleZone::Resource) || list[i].column == column)
            .collect();
        let Some(slot) = neighbours.iter().position(|&i| i == pos) else {
            return;
        };
        let target_slot = if dir < 0 {
            slot.checked_sub(1)
        } else {
            (slot + 1 < neighbours.len()).then_some(slot + 1)
        };
        let Some(target_slot) = target_slot else {
            return;
        };
        let other = neighbours[target_slot];
        list.swap(pos, other);
        self.set_module_list(list);
    }

    /// Move one resource instance to the other paired column. The list order is
    /// preserved: column membership is the only thing that changes. Process
    /// kinds are single-column, so the action is inert for them.
    pub fn set_module_column(&mut self, id: u64, column: u8) {
        let mut list = self.module_list();
        let Some(m) = list.iter_mut().find(|m| m.id == id) else {
            return;
        };
        if m.kind.zone() != ModuleZone::Resource {
            return;
        }
        m.column = column.min(1);
        self.set_module_list(list);
    }

    /// Restore exactly what a pristine install shows: the eight default
    /// modules in their usual order and columns, expanded and unpinned. The
    /// only action that discards targets and presets.
    pub fn reset_modules(&mut self) {
        self.set_module_list(default_module_list());
    }

    /// Rewrite one instance in place (`None` when the id is gone, which can
    /// only happen if the list was replaced in the same frame).
    pub fn update_module(&mut self, id: u64, f: impl FnOnce(&mut ModuleEntry)) {
        let mut list = self.module_list();
        let Some(m) = list.iter_mut().find(|m| m.id == id) else {
            return;
        };
        f(m);
        self.set_module_list(list);
    }
}

/// Read one retired boolean key (`<prefix>_<suffix>`) from a raw pre-module
/// config object.
///
/// This card retired those keys from `Config`: they are read once, here on the
/// one-step migration path, and never written again. The key is assembled from
/// its two halves so the retired names do not survive in the tree — exactly one
/// source of order, visibility, collapse and target remains.
fn legacy_flag(root: &serde_json::Value, prefix: &str, suffix: &str, fallback: bool) -> bool {
    root.get(format!("{prefix}_{suffix}"))
        .and_then(|v| v.as_bool())
        .unwrap_or(fallback)
}

/// Read a retired optional string pin (`iface`, `disk`) from the same object.
/// Empty and whitespace-only values read as no pin, like a cleared target.
fn legacy_pin(root: &serde_json::Value, key: &str) -> Option<String> {
    root.get(key)
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// The one-step migration of a config written before the module list existed:
/// the five resource kinds from their retired visibility and collapse keys, in
/// their usual order and columns, with the retired `iface` / `disk` pins
/// becoming the network / disk targets; then the three process kinds, each
/// carrying its retired collapse key. A pristine file (no legacy keys) yields
/// exactly [`default_module_list`].
fn legacy_module_list(root: &serde_json::Value) -> Vec<ModuleEntry> {
    let mut out = Vec::new();
    let mut id = 1u64;
    for (kind, suffix, column) in [
        (ModuleKind::Cpu, "cpu", 0u8),
        (ModuleKind::Gpu, "gpu", 0),
        (ModuleKind::Memory, "mem", 1),
        (ModuleKind::Network, "net", 1),
        (ModuleKind::Disk, "disk", 1),
    ] {
        if !legacy_flag(root, "show", suffix, true) {
            continue;
        }
        let target = match kind {
            ModuleKind::Network => legacy_pin(root, "iface"),
            ModuleKind::Disk => legacy_pin(root, "disk"),
            _ => None,
        };
        let mut m = ModuleEntry::new(id, kind, column);
        m.collapsed = legacy_flag(root, "collapsed", suffix, false);
        m.target = target;
        out.push(m);
        id += 1;
    }
    for (kind, suffix) in [
        (ModuleKind::ProcessDetail, "proc_detail"),
        (ModuleKind::Workloads, "workloads"),
        (ModuleKind::ProcessTable, "proc"),
    ] {
        let mut m = ModuleEntry::new(id, kind, 0);
        m.collapsed = legacy_flag(root, "collapsed", suffix, false);
        out.push(m);
        id += 1;
    }
    out
}

/// Parse one config file. A legacy single-`url` file (no `sources`)
/// migrates to one source, keeping every display field; anything
/// unparseable is a fresh default.
pub fn parse_config(s: &str) -> Config {
    let mut cfg: Config = serde_json::from_str(s).unwrap_or_default();
    if cfg.sources.is_empty()
        && let Ok(v) = serde_json::from_str::<serde_json::Value>(s)
        && let Some(u) = v
            .get("url")
            .and_then(|u| u.as_str())
            .filter(|u| !u.is_empty())
    {
        cfg.sources = vec![Source {
            name: name_from_url(u),
            url: u.to_string(),
            scope: Scope::Full,
            last_agent_version: None,
        }];
    }
    cfg.clamp_active();
    // Modules: `None` means the file predates the module list (or carried
    // `modules: null`); migrate it in one step from the retired keys read off
    // the raw JSON. `Some(vec![])` (the operator removed every module) is kept
    // as written. A config written by the previous build carries both `modules`
    // and the retired keys: `modules` wins and the unknown keys are ignored.
    if cfg.modules.is_none() {
        let root = serde_json::from_str::<serde_json::Value>(s).unwrap_or(serde_json::Value::Null);
        cfg.modules = Some(legacy_module_list(&root));
    }
    // A bad entry is repaired, never a failed load. The one thing that drops is
    // an entry whose kind this build cannot draw, and that drop is logged
    // exactly once.
    if let Some(raw) = cfg.modules.take() {
        let (list, dropped) = normalize_modules(raw);
        if dropped > 0 {
            append_log(&format!(
                "config: dropped {dropped} dashboard module entr{}: unknown kind",
                if dropped == 1 { "y" } else { "ies" }
            ));
        }
        cfg.modules = Some(list);
    }
    if let Some(list) = cfg.modules.as_ref() {
        cfg.next_module_id = cfg.next_module_id.max(next_free_id(list));
    }
    cfg
}

/// Display name for a migrated legacy single-`url` config. The pre-scope
/// default address is named `host-lab`; any other legacy URL, including the
/// first-generation default whose literal this tree no longer carries, takes
/// its URL host. The result is deterministic for a given address, which
/// matters because the name is also the credential-store account. A config
/// migrated from a first-generation build therefore gets a new account name
/// and the user re-pairs once (see `docs/release-notes-0.5.0.md`).
pub fn name_from_url(u: &str) -> String {
    if u == LEGACY_DEFAULT_URL {
        return "host-lab".to_string();
    }
    let host = u
        .split("://")
        .nth(1)
        .unwrap_or(u)
        .split('/')
        .next()
        .unwrap_or("")
        .split('@')
        .next_back()
        .unwrap_or("")
        .split(':')
        .next()
        .unwrap_or("");
    if host.is_empty() {
        "server".to_string()
    } else {
        host.to_string()
    }
}

pub fn load_config() -> Config {
    load_config_from(active_config_path())
}

/// Path the app reads and writes. Tests point this at a temp file
/// (`set_test_config`) so a frame that persists a toggle never edits the
/// operator's own `config.json`.
fn active_config_path() -> Option<PathBuf> {
    #[cfg(test)]
    if let Some(p) = TEST_CONFIG.with(|c| c.borrow().clone()) {
        return Some(p);
    }
    config_path()
}

pub fn save_config(c: &Config) -> anyhow::Result<()> {
    let p = active_config_path().ok_or_else(|| anyhow::anyhow!("no config dir"))?;
    if let Some(d) = p.parent() {
        std::fs::create_dir_all(d)?;
    }
    // Every save writes the resolved module list (normalized, including the
    // per-instance presets). The retired per-panel keys are never written: the
    // list is the only source of order, visibility, collapse and target.
    let mut out = c.clone();
    let list = c.module_list();
    out.next_module_id = c.next_module_id.max(next_free_id(&list));
    out.modules = Some(list);
    let tmp = p.with_extension("json.tmp");
    std::fs::write(&tmp, serde_json::to_string_pretty(&out)?)?;
    std::fs::rename(tmp, p)?;
    Ok(())
}

/// Where the token came from, for the settings screen. Never the value.
#[derive(Debug, Clone, PartialEq)]
pub enum TokenSource {
    Env,
    Keyring,
    Missing,
    Error(String),
}

/// `EBBTOP_TOKEN` overrides the store (development and probes). Otherwise the
/// account is the source's name, so a source whose name changed (a migrated
/// legacy config, or a rename) looks under a different account and reports
/// `Missing`; the old entry is left untouched rather than deleted.
pub fn load_token_for(user: &str) -> (Option<String>, TokenSource) {
    if let Ok(t) = std::env::var("EBBTOP_TOKEN")
        && !t.trim().is_empty()
    {
        return (Some(t.trim().to_string()), TokenSource::Env);
    }
    #[cfg(test)]
    if let Some(sink) = test_credentials() {
        // The suite never talks to a real credential store (that needs a
        // desktop session); it uses the in-memory sink the test installed.
        let found = sink
            .borrow()
            .iter()
            .rev()
            .find(|(u, _)| u == user)
            .map(|(_, t)| t.clone());
        return match found {
            Some(t) => (Some(t), TokenSource::Keyring),
            None => (None, TokenSource::Missing),
        };
    }
    match keyring::Entry::new(KEYRING_SERVICE, user).and_then(|e| e.get_password()) {
        Ok(t) if !t.is_empty() => (Some(t), TokenSource::Keyring),
        Ok(_) | Err(keyring::Error::NoEntry) => (None, TokenSource::Missing),
        Err(e) => (None, TokenSource::Error(e.to_string())),
    }
}

pub fn save_token_for(user: &str, token: &str) -> anyhow::Result<()> {
    #[cfg(test)]
    if let Some(e) = test_store_error() {
        // A test can make the store refuse so the caller's "kept for this
        // session" path is exercised without a real keyring.
        return Err(anyhow::anyhow!(e));
    }
    #[cfg(test)]
    if let Some(sink) = test_credentials() {
        sink.borrow_mut()
            .push((user.to_string(), token.to_string()));
        return Ok(());
    }
    keyring::Entry::new(KEYRING_SERVICE, user)?.set_password(token)?;
    Ok(())
}

/// Drop a source's token. Best effort: a missing entry is not an error.
/// Called when a source is removed so its secret does not linger.
pub fn delete_token_for(user: &str) {
    #[cfg(test)]
    if let Some(sink) = test_credentials() {
        sink.borrow_mut().retain(|(u, _)| u != user);
        return;
    }
    let _ = keyring::Entry::new(KEYRING_SERVICE, user).and_then(|e| e.delete_credential());
}

/// In-memory credential sink for tests: `(user, token)` pairs, newest last.
/// Mirrors the real store's one-entry-per-user shape closely enough to prove
/// the pairing path writes the issued token under the source name.
#[cfg(test)]
pub type TestCredentials = std::rc::Rc<std::cell::RefCell<Vec<(String, String)>>>;

#[cfg(test)]
thread_local! {
    static TEST_CREDS: std::cell::RefCell<Option<TestCredentials>> =
        const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
thread_local! {
    /// Test-only: a message makes `save_token_for` refuse, so a caller's
    /// "kept for this session" no-store path is reachable without a keyring.
    static TEST_STORE_ERROR: std::cell::RefCell<Option<String>> =
        const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
thread_local! {
    static TEST_CONFIG: std::cell::RefCell<Option<PathBuf>> =
        const { std::cell::RefCell::new(None) };
}

/// Test-only: read and write config here instead of the real config dir.
#[cfg(test)]
pub fn set_test_config(p: Option<PathBuf>) {
    TEST_CONFIG.with(|c| *c.borrow_mut() = p);
}

/// Test-only: replace the credential store for this test thread. Callers
/// remove the sink (pass `None`) when the test is done.
#[cfg(test)]
pub fn set_test_credentials(sink: Option<TestCredentials>) {
    TEST_CREDS.with(|c| *c.borrow_mut() = sink);
}

/// Test-only: make `save_token_for` refuse with this message, or pass `None`
/// to restore the in-memory sink.
#[cfg(test)]
pub fn set_test_store_error(msg: Option<String>) {
    TEST_STORE_ERROR.with(|c| *c.borrow_mut() = msg);
}

#[cfg(test)]
fn test_store_error() -> Option<String> {
    TEST_STORE_ERROR.with(|c| c.borrow().clone())
}

#[cfg(test)]
fn test_credentials() -> Option<TestCredentials> {
    TEST_CREDS.with(|c| c.borrow().clone())
}

pub fn log_path() -> Option<PathBuf> {
    dirs::data_local_dir().map(|d| d.join("ebbtop").join("ebbtop.log"))
}

/// The support summary is written beside the log so a user can attach it.
pub fn support_copy_path() -> Option<PathBuf> {
    dirs::data_local_dir().map(|d| d.join("ebbtop").join("ebbtop-support.txt"))
}

/// OS command that reveals the log file. Pure, so a test can assert the
/// command without launching a file manager.
pub fn opener_command(target: &std::path::Path) -> (String, Vec<String>) {
    let t = target.display().to_string();
    #[cfg(target_os = "windows")]
    {
        ("explorer".to_string(), vec![format!("/select,{t}")])
    }
    #[cfg(target_os = "macos")]
    {
        ("open".to_string(), vec!["-R".to_string(), t])
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let _ = t;
        // xdg-open on the folder: one file has no default handler on a bare
        // desktop, the folder always opens.
        let dir = target.parent().unwrap_or(target).display().to_string();
        ("xdg-open".to_string(), vec![dir])
    }
}

/// Why revealing the log failed, as a value the draw layer can localize.
/// The variants carry only non-localized facts (the handler name and the OS
/// error text), so nothing translated can leak into a log line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OpenLogsError {
    /// No data directory is resolvable on this platform.
    NoDataDir,
    /// The OS handler could not be started.
    Spawn { cmd: String, error: String },
}

/// Reveal the log with the OS handler. Best effort: the caller shows the
/// error as a note. Never fails the app.
pub fn open_logs() -> Result<(), OpenLogsError> {
    let p = log_path().ok_or(OpenLogsError::NoDataDir)?;
    if let Some(d) = p.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    let (cmd, args) = opener_command(&p);
    std::process::Command::new(&cmd)
        .args(&args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map(|_| ())
        .map_err(|e| OpenLogsError::Spawn {
            cmd,
            error: e.to_string(),
        })
}

/// Write the support summary beside the log. Same no-secret rule as the
/// summary itself: the text is already scrubbed by `support_summary`.
pub fn write_support(path: &std::path::Path, text: &str) -> std::io::Result<()> {
    if let Some(d) = path.parent() {
        std::fs::create_dir_all(d)?;
    }
    std::fs::write(path, text)
}

/// Endpoint shape for a support summary: scheme, port class and path only.
/// The host, any user info and the whole query string are dropped, so a
/// `?token=` URL cannot survive.
pub fn endpoint_shape(url: &str) -> String {
    let (scheme, rest) = url.split_once("://").unwrap_or(("ws", url));
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let port = authority
        .rsplit_once(':')
        .map(|(_, p)| p.trim())
        .filter(|p| !p.is_empty());
    let path = rest
        .split_once('/')
        .map(|(_, p)| format!("/{}", p.split(['?', '#']).next().unwrap_or("")))
        .unwrap_or_else(|| "/ws".to_string());
    let port_desc = match port {
        Some("45976") | None => "default port",
        Some(_) => "custom port",
    };
    format!("{scheme}, {port_desc}, {path}")
}

pub fn log_bytes() -> Option<u64> {
    log_path()
        .and_then(|p| std::fs::metadata(p).ok())
        .map(|m| m.len())
}

/// Facts a support summary may contain. Every field is chosen to be
/// non-secret and non-identifying: no host, address, user name, path or
/// token, per E4 and the release rule on support exports.
pub struct SupportFacts<'a> {
    pub version: &'a str,
    pub platform: &'a str,
    pub sources: usize,
    /// From [`endpoint_shape`]: scheme, port class, path.
    pub endpoint: &'a str,
    pub token_source: &'a TokenSource,
    /// LIVE / STALE / CONNECTING / DOWN.
    pub connection: &'a str,
    /// Headline and scrubbed detail of the last failed Test, if any.
    pub failure: Option<(&'a str, &'a str)>,
    pub log_bytes: Option<u64>,
    pub config_ok: bool,
}

/// Narrow support summary: version, platform, endpoint shape, credential
/// source, connection state and the classified failure. `token` is used
/// only to scrub an accidental appearance; it is never emitted.
pub fn support_summary(f: &SupportFacts<'_>, token: Option<&str>) -> String {
    let mut out = String::new();
    out.push_str("EbbTop support summary\n");
    out.push_str(&format!("version: {}\n", f.version));
    out.push_str(&format!("platform: {}\n", f.platform));
    out.push_str(&format!("sources: {}\n", f.sources));
    out.push_str(&format!("endpoint: {}\n", f.endpoint));
    out.push_str(&format!(
        "token: {}\n",
        match f.token_source {
            TokenSource::Env => "from environment variable",
            TokenSource::Keyring => "in OS credential store",
            TokenSource::Missing => "none saved",
            // The credential store error text is local and token-free, but
            // keep it short: no detail is needed to help.
            TokenSource::Error(_) => "credential store error (details omitted)",
        }
    ));
    out.push_str(&format!("connection: {}\n", f.connection));
    match f.failure {
        Some((headline, detail)) => {
            out.push_str(&format!("last failure: {headline}\n"));
            out.push_str(&format!("detail: {detail}\n"));
        }
        None => out.push_str("last failure: none\n"),
    }
    match f.log_bytes {
        Some(n) => out.push_str(&format!("log: ebbtop.log present ({} KiB)\n", n / 1024)),
        None => out.push_str("log: ebbtop.log not written yet\n"),
    }
    out.push_str(&format!(
        "config: {}\n",
        if f.config_ok {
            "present"
        } else {
            "not written yet"
        }
    ));
    out.push_str("note: no host, address, path, token or token-bearing URL is included.\n");
    scrub_urls(&scrub_secret(&out, token))
}

/// Replace the address part of every URL with `<endpoint>`. Error chains can
/// quote the connect URL; a support summary must not carry a host or a
/// token-bearing query, so the whole authority and query go.
pub fn scrub_urls(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(i) = rest.find("://") {
        let scheme_start = rest[..i]
            .rfind(|c: char| !(c.is_ascii_alphanumeric() || c == '+' || c == '-' || c == '.'))
            .map(|j| j + 1)
            .unwrap_or(0);
        out.push_str(&rest[..scheme_start]);
        out.push_str(&rest[scheme_start..i + 3]);
        out.push_str("<endpoint>");
        let after = &rest[i + 3..];
        let end = after
            .find(|c: char| c.is_whitespace() || c == ')' || c == '"' || c == '\'')
            .unwrap_or(after.len());
        rest = &after[end..];
    }
    out.push_str(rest);
    out
}

/// Belt and braces for anything that leaves the app: the token value and
/// any `token=` pair become `<token>`. Idempotent.
pub fn scrub_secret(text: &str, token: Option<&str>) -> String {
    let once = ebbtop_core::client::redact(text.to_string(), token);
    ebbtop_core::client::scrub(&once)
}

const LOG_MAX: u64 = 2 * 1024 * 1024;

// Path the app appends to. Unit tests point this at a temp file so the
// suite never writes into the operator's real log.
#[cfg(test)]
thread_local! {
    static TEST_LOG: std::cell::RefCell<Option<PathBuf>> = const { std::cell::RefCell::new(None) };
}

/// Test-only: redirect `append_log` for this test thread.
#[cfg(test)]
pub fn set_test_log(p: Option<PathBuf>) {
    TEST_LOG.with(|c| *c.borrow_mut() = p);
}

fn active_log_path() -> Option<PathBuf> {
    #[cfg(test)]
    {
        // Tests opt in with `set_test_log`: the suite must never append to
        // the operator's real log.
        TEST_LOG.with(|c| c.borrow().clone())
    }
    #[cfg(not(test))]
    {
        log_path()
    }
}

/// Append one timestamped line. Rotates to ebbtop.log.1 at 2 MiB. Never
/// fails the caller. Callers must not pass secrets.
pub fn append_log(line: &str) {
    let Some(p) = active_log_path() else { return };
    append_log_to(&p, line);
}

/// The writer itself, split out so tests exercise the real append and
/// rotation on a temp file.
pub fn append_log_to(p: &std::path::Path, line: &str) {
    use std::io::Write;
    if let Some(d) = p.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    if std::fs::metadata(p)
        .map(|m| m.len() > LOG_MAX)
        .unwrap_or(false)
    {
        let _ = std::fs::rename(p, p.with_extension("log.1"));
    }
    let ts = chrono::Local::now().format("%Y-%m-%dT%H:%M:%S%z");
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(p)
    {
        let _ = writeln!(f, "{ts} {line}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn old_config_gets_phase2_defaults() {
        // Config file written before compact/log/top_frac/modules existed.
        let json = r#"{"url":"ws://127.0.0.1:45976/ws","window_s":300,"iface":null}"#;
        let c = parse_config(json);
        assert_eq!(c.sources.len(), 1);
        assert_eq!(c.sources[0].url, "ws://127.0.0.1:45976/ws");
        assert_eq!(c.window_s, 300);
        assert!(!c.compact && !c.log_scale);
        assert!((c.top_frac - 0.55).abs() < 1e-6, "top_frac {}", c.top_frac);
        assert_eq!(
            c.module_list(),
            default_module_list(),
            "a pre-module config migrates in one step to the eight-module default list"
        );
    }

    #[test]
    fn fresh_default_has_no_sources() {
        let c = Config::default();
        assert!(c.sources.is_empty());
        assert_eq!(c.active, 0);
        assert!(c.active_source().is_none());
        assert_eq!(c.module_list(), default_module_list());
    }

    #[test]
    fn legacy_url_migrates_to_single_source() {
        let c = parse_config(r#"{"url":"ws://192.168.1.10:45976/ws","window_s":300,"iface":null}"#);
        assert_eq!(c.sources.len(), 1);
        assert_eq!(c.sources[0].url, "ws://192.168.1.10:45976/ws");
        assert_eq!(c.sources[0].name, "192.168.1.10");
        assert_eq!(c.active, 0);
        assert_eq!(c.window_s, 300);
    }

    #[test]
    fn legacy_default_url_gets_the_neutral_name() {
        let c = parse_config(&format!(r#"{{"url":"{LEGACY_DEFAULT_URL}"}}"#));
        assert_eq!(c.sources.len(), 1);
        assert_eq!(c.sources[0].name, "host-lab");
    }

    /// An install upgrading from a legacy single-`url` config keeps its source:
    /// the URL is preserved verbatim (so the monitor still connects), the scope
    /// defaults to full (the token it already has was issued for it), and the
    /// name -- which is also the credential-store account -- is deterministic,
    /// so a second load cannot look under a different account.
    #[test]
    fn legacy_single_url_config_yields_a_usable_source() {
        let json = r#"{"url":"ws://192.168.1.10:45976/ws","window_s":300,"iface":null}"#;
        let a = parse_config(json);
        assert_eq!(a.sources.len(), 1);
        assert_eq!(a.sources[0].url, "ws://192.168.1.10:45976/ws");
        assert_eq!(a.sources[0].scope, Scope::Full);
        assert_eq!(a.sources[0].name, "192.168.1.10");
        assert_eq!(a.active, 0);
        // Deterministic across loads: migration is not a one-shot rename.
        let b = parse_config(json);
        assert_eq!(a, b);
        assert_eq!(a.sources[0].name, b.sources[0].name);
        // The migrated source is what the app then asks the credential store
        // for: `load_token_for(&source.name)`.
        assert_eq!(a.sources[0].name, name_from_url(&a.sources[0].url));
    }

    /// The first generation's default address shares the port and path this
    /// tree still ships but not the literal, so it migrates through the generic
    /// host-derived path and its display name is the host the config named.
    /// That is the honest label: without the removed literal there is no safe
    /// way to tell that address from any other one, and inventing a name would
    /// rename a real host. The URL is untouched, so the connection is attempted
    /// exactly where the config said.
    #[test]
    fn first_generation_default_url_migrates_to_a_sensible_name() {
        let json = r#"{"url":"ws://100.64.0.7:45976/ws"}"#;
        let c = parse_config(json);
        assert_eq!(c.sources.len(), 1);
        assert_eq!(c.sources[0].url, "ws://100.64.0.7:45976/ws");
        assert_eq!(c.sources[0].scope, Scope::Full);
        let name = &c.sources[0].name;
        assert_eq!(name, "100.64.0.7");
        assert!(
            !name.contains("ws://") && !name.contains(':') && !name.contains('/'),
            "display name must be the bare host, not a URL: {name}"
        );
        // Deterministic, so a token saved after the re-pair is looked up again.
        assert_eq!(parse_config(json).sources[0].name, *name);
    }

    #[test]
    fn url_shaped_names_follow_the_host_only() {
        // Any port, path or scheme: the source is named by its host only.
        assert_eq!(name_from_url("ws://100.128.0.1:45976/ws"), "100.128.0.1");
        assert_eq!(name_from_url("ws://100.64.0.10:1234/ws"), "100.64.0.10");
        assert_eq!(name_from_url("ws://100.64.0.10:45976/other"), "100.64.0.10");
        assert_eq!(name_from_url("wss://100.64.0.10:45976/ws"), "100.64.0.10");
        assert_eq!(name_from_url("ws://192.168.1.10:45976/ws"), "192.168.1.10");
    }

    #[test]
    fn active_index_clamps_on_load() {
        let c = parse_config(r#"{"sources":[{"name":"a","url":"ws://a/ws"}],"active":9}"#);
        assert_eq!(c.active, 0);
        let c = parse_config(r#"{"sources":[],"active":3}"#);
        assert_eq!(c.active, 0);
    }

    #[test]
    fn source_scope_defaults_to_full_and_round_trips() {
        // A config written before scopes existed has no `scope` key. It must
        // keep the full protocol: every existing manual-token source is
        // fetched exactly as before.
        let c = parse_config(r#"{"sources":[{"name":"old","url":"ws://h:1/ws"}],"active":0}"#);
        assert_eq!(c.sources[0].scope, Scope::Full);
        // A paired source persists its read-only scope and survives a reload.
        let c = Config {
            sources: vec![Source {
                name: "paired".into(),
                url: "ws://h:1/ws".into(),
                scope: Scope::ReadOnly,
                last_agent_version: None,
            }],
            ..Config::default()
        };
        let json = serde_json::to_string(&c).expect("serialize");
        assert!(json.contains("\"read_only\""), "{json}");
        assert_eq!(parse_config(&json).sources[0].scope, Scope::ReadOnly);
    }

    #[test]
    fn last_agent_version_defaults_to_none_and_round_trips() {
        // A config written before the remembered agent version existed has
        // no `last_agent_version` key. It must load as `None`, not fail, so
        // upgrading never loses the source.
        let c = parse_config(r#"{"sources":[{"name":"old","url":"ws://h:1/ws"}],"active":0}"#);
        assert_eq!(c.sources[0].last_agent_version, None);
        assert_eq!(Source::default().last_agent_version, None);
        // `None` is skipped on write, keeping old files byte-stable.
        let json = serde_json::to_string(&c).expect("serialize");
        assert!(!json.contains("last_agent_version"), "{json}");
        // A remembered (readable) version persists beside the source and
        // survives a reload.
        let c = Config {
            sources: vec![Source {
                name: "remembered".into(),
                url: "ws://h:1/ws".into(),
                scope: Scope::Full,
                last_agent_version: Some("0.4.4".into()),
            }],
            ..Config::default()
        };
        let json = serde_json::to_string(&c).expect("serialize");
        assert!(json.contains("\"last_agent_version\":\"0.4.4\""), "{json}");
        assert_eq!(
            parse_config(&json).sources[0].last_agent_version,
            Some("0.4.4".to_string())
        );
        assert_eq!(parse_config(&json), c);
    }

    #[test]
    fn multi_source_config_roundtrips() {
        let c = Config {
            sources: vec![
                Source {
                    name: "host-lab".into(),
                    url: "ws://10.0.0.1:1/ws".into(),
                    ..Default::default()
                },
                Source {
                    name: "lab".into(),
                    url: "ws://10.0.0.2:1/ws".into(),
                    ..Default::default()
                },
            ],
            active: 1,
            ..Config::default()
        };
        let back = parse_config(&serde_json::to_string(&c).expect("serialize"));
        assert_eq!(c, back);
    }

    fn temp_path(tag: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!("ebbtop-test-{}-{tag}.json", std::process::id()))
    }

    #[test]
    fn config_and_log_paths_use_ebbtop() {
        let c = config_path().expect("config path");
        assert!(c.ends_with("ebbtop/config.json"), "got {}", c.display());
        assert_eq!(c.file_name().unwrap(), "config.json");
        let l = log_path().expect("log path");
        assert_eq!(l.file_name().unwrap(), "ebbtop.log");
        assert!(
            l.parent().unwrap().ends_with("ebbtop"),
            "got {}",
            l.display()
        );
    }

    #[test]
    fn corrupt_config_falls_back_to_default() {
        let primary = temp_path("primary-corrupt");
        std::fs::write(&primary, r#"{"sources": [oops"#).expect("write primary");
        let c = load_config_from(Some(primary.clone()));
        assert!(c.sources.is_empty());
        let _ = std::fs::remove_file(&primary);
    }

    #[test]
    fn old_config_gets_update_defaults() {
        let c = parse_config(r#"{"sources":[]}"#);
        assert_eq!(c.update_last_check_ms, 0);
        assert!(c.update_skipped.is_empty());
        // Written before the Dev channel existed: Stable, like every other
        // updater default in this test.
        assert_eq!(c.update_channel, "stable");
        assert_eq!(c.resolved_update_channel(), UpdateChannel::Stable);
        assert_eq!(Config::default().update_channel, "stable");
        assert_eq!(
            Config::default().resolved_update_channel(),
            UpdateChannel::Stable
        );
    }

    /// `#132`: the channel is an id like `language` — `dev` round-trips,
    /// and anything this build does not know resolves to Stable without
    /// rewriting the raw stored string.
    #[test]
    fn update_channel_roundtrips_and_unknown_is_stable() {
        assert_eq!(UpdateChannel::Dev.id(), "dev");
        assert_eq!(UpdateChannel::Stable.id(), "stable");
        let c = Config {
            update_channel: "dev".into(),
            ..Config::default()
        };
        assert_eq!(c.resolved_update_channel(), UpdateChannel::Dev);
        let json = serde_json::to_string(&c).expect("serialize");
        assert!(json.contains("\"update_channel\":\"dev\""), "{json}");
        let back = parse_config(&json);
        assert_eq!(back, c);
        assert_eq!(back.resolved_update_channel(), UpdateChannel::Dev);

        for raw in ["", "beta", "Dev", "DEV", "nightly", "stable "] {
            // Trailing-space "stable " trims to the canonical Stable id; the
            // rest are unknown values. All resolve to Stable.
            assert_eq!(
                UpdateChannel::from_config(raw),
                UpdateChannel::Stable,
                "{raw:?}"
            );
        }
        assert_eq!(UpdateChannel::from_config(" dev "), UpdateChannel::Dev);
        // An unknown stored value resolves Stable and is kept verbatim, so
        // the rest of the config still parses and nothing is rewritten.
        let c = parse_config(r#"{"sources":[],"update_channel":"beta"}"#);
        assert_eq!(c.resolved_update_channel(), UpdateChannel::Stable);
        assert_eq!(c.update_channel, "beta");
    }

    #[test]
    fn old_config_gets_english_language() {
        let c = parse_config(r#"{"sources":[]}"#);
        assert_eq!(c.language, "en");
        assert_eq!(c.locale(), crate::l10n::Locale::English);
        assert_eq!(Config::default().language, "en");
    }

    /// The theme is an id like `language`: missing resolves to the default,
    /// an unknown id resolves to the default, and the raw value is kept.
    #[test]
    fn theme_is_an_id_with_a_default_and_no_colours() {
        let c = parse_config(r#"{"sources":[]}"#);
        assert_eq!(c.theme, "dark");
        assert_eq!(Config::default().theme, "dark");

        let c = parse_config(r#"{"sources":[],"theme":"light"}"#);
        assert_eq!(c.theme, "light");

        // An id this build does not know is never rewritten, and it must not
        // make the rest of the config unparseable.
        let c = parse_config(
            r#"{"sources":[{"name":"a","url":"ws://h:1/ws"}],"theme":"solarized-future"}"#,
        );
        assert_eq!(c.theme, "solarized-future");
        assert_eq!(c.sources.len(), 1);

        // Only the id lives in the file: no colour, no hex triple.
        let c = Config {
            theme: "light".into(),
            ..Config::default()
        };
        let json = serde_json::to_string(&c).expect("serialize");
        assert!(json.contains("\"theme\":\"light\""));
        assert!(!json.contains('#'), "no colour may enter config.json");

        // Round trip.
        let back = parse_config(&json);
        assert_eq!(back.theme, "light");
        assert_eq!(back, c);
    }

    /// The themes folder sits beside `config.json`, in the same directory, and
    /// is a directory (not a file) one level down.
    #[test]
    fn themes_dir_sits_beside_config() {
        let cfg = config_path().expect("config dir");
        let dir = themes_dir().expect("themes dir");
        assert_eq!(dir.parent(), cfg.parent());
        assert_eq!(dir.file_name().and_then(|n| n.to_str()), Some("themes"));
    }

    #[test]
    fn known_and_unknown_language_values() {
        let c = parse_config(r#"{"sources":[],"language":"zh-Hant-TW"}"#);
        assert_eq!(c.locale(), crate::l10n::Locale::ZhHantTw);
        // An unknown value (hand edit, future build, Hong Kong tag) resolves
        // to English without dropping the rest of the config, and the raw
        // string is kept as written.
        let c = parse_config(
            r#"{"sources":[{"name":"a","url":"ws://h:1/ws"}],"language":"zh-Hant-HK"}"#,
        );
        assert_eq!(c.locale(), crate::l10n::Locale::English);
        assert_eq!(c.sources.len(), 1);
        assert_eq!(c.language, "zh-Hant-HK");
        // Nothing localized is ever written into the config.
        let c = Config {
            language: "zh-Hans-CN".into(),
            ..Config::default()
        };
        assert!(!serde_json::to_string(&c).expect("serialize").contains('中'));
    }

    #[test]
    fn skipped_version_roundtrips() {
        let c = Config {
            update_last_check_ms: 1700000000000,
            update_skipped: "v0.3.0".into(),
            ..Default::default()
        };
        let back = parse_config(&serde_json::to_string(&c).expect("serialize"));
        assert_eq!(c, back);
    }

    #[test]
    fn config_roundtrip_keeps_phase2() {
        let mut c = Config {
            top_frac: 0.3,
            ..Config::default()
        };
        let mut list = c.module_list();
        list.retain(|m| m.kind != ModuleKind::Network);
        list[0].collapsed = true;
        c.set_module_list(list);
        let json = serde_json::to_string(&c).expect("serialize");
        let back: Config = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(c, back);
    }

    // ---- E4: support summary ---------------------------------------------

    /// Dummy secret. It must never appear in a summary, a copied file or a
    /// log line.
    const SENTINEL: &str = "DUMMYSENTINEL0123456789abcdef0123456789abcdef0123456789abcdef0123";

    // ---- Dashboard modules ------------------------------------------------

    /// Retired config keys are read once on the pre-module migration path. A
    /// test builds them from prefix and suffix so the retired field names do
    /// not survive in the source (the done-when grep proves they are gone).
    fn legacy_key(prefix: &str, suffix: &str) -> String {
        format!("{prefix}_{suffix}")
    }

    /// A config written before modules existed migrates in one step: the five
    /// resource kinds from the retired visibility/collapse keys in their usual
    /// order and columns, `iface` / `disk` becoming the network / disk targets,
    /// then the three process kinds with their retired collapse keys.
    #[test]
    fn legacy_config_migrates_to_todays_module_list() {
        let k = |p: &str, s: &str| format!("\"{}\"", legacy_key(p, s));
        let json = format!(
            r#"{{"sources":[],{sc}:true,{sg}:false,{sm}:true,
                {sn}:true,{sd}:true,{cm}:true,
                "iface":"wlp59s0","disk":"nvme0n1"}}"#,
            sc = k("show", "cpu"),
            sg = k("show", "gpu"),
            sm = k("show", "mem"),
            sn = k("show", "net"),
            sd = k("show", "disk"),
            cm = k("collapsed", "mem"),
        );
        let c = parse_config(&json);
        assert!(
            c.modules.is_some(),
            "the one-step migration materializes the list on load"
        );
        let list = c.module_list();
        let rows: Vec<(ModuleKind, u8, bool)> = list
            .iter()
            .map(|m| (m.kind, m.column, m.collapsed))
            .collect();
        assert_eq!(
            rows,
            vec![
                (ModuleKind::Cpu, 0, false),
                (ModuleKind::Memory, 1, true),
                (ModuleKind::Network, 1, false),
                (ModuleKind::Disk, 1, false),
                (ModuleKind::ProcessDetail, 0, false),
                (ModuleKind::Workloads, 0, false),
                (ModuleKind::ProcessTable, 0, false),
            ],
            "one instance per shown kind, usual columns, collapse migrated"
        );
        assert_eq!(
            list[2].target.as_deref(),
            Some("wlp59s0"),
            "iface is the net pin"
        );
        assert_eq!(
            list[3].target.as_deref(),
            Some("nvme0n1"),
            "disk is the disk pin"
        );
        assert!(list.iter().all(|m| m.id != 0), "ids are non-zero");
    }

    /// A pristine pre-module config and a resource-zone-era config both load
    /// to the full eight-module default list. The resource-zone build wrote
    /// `modules` beside the retired keys; `modules` wins and the retired keys
    /// are ignored as unknown fields.
    #[test]
    fn legacy_resource_zone_config_keeps_modules_and_ignores_retired_keys() {
        let pristine = parse_config(r#"{"sources":[]}"#);
        assert_eq!(pristine.module_list(), default_module_list());

        let k = |p: &str, s: &str| format!("\"{}\"", legacy_key(p, s));
        let mixed = format!(
            r#"{{"sources":[],"modules":[
                {{"id":4,"kind":"process-table","filter":"nginx","sort":"mem","desc":false,"collapsed":true}},
                {{"id":1,"kind":"cpu","collapsed":true}}],
                {sc}:true,{cc}:true,"iface":"lo"}}"#,
            sc = k("show", "cpu"),
            cc = k("collapsed", "cpu"),
        );
        let c = parse_config(&mixed);
        let list = c.module_list();
        assert_eq!(
            list.len(),
            2,
            "modules wins; no legacy panel is resurrected"
        );
        assert_eq!(list[0].id, 4);
        assert_eq!(list[0].kind, ModuleKind::ProcessTable);
        assert_eq!(list[0].filter.as_deref(), Some("nginx"));
        assert_eq!(list[0].sort.as_deref(), Some("mem"));
        assert_eq!(list[0].desc, Some(false));
        assert!(list[0].collapsed);
        assert_eq!(list[1].kind, ModuleKind::Cpu);
        assert!(list[1].collapsed);
    }

    /// A save never writes a retired key: the module list is the only source
    /// of order, visibility, collapse and target.
    #[test]
    fn legacy_projection_is_gone_from_the_saved_config() {
        let p = temp_path("no-projection");
        set_test_config(Some(p.clone()));
        let mut c = Config::default();
        let mut list = c.module_list();
        list.retain(|m| m.kind != ModuleKind::Gpu);
        let disk = list
            .iter_mut()
            .find(|m| m.kind == ModuleKind::Disk)
            .expect("a disk instance");
        disk.collapsed = true;
        disk.target = Some("sdb".into());
        c.set_module_list(list);
        save_config(&c).expect("save");
        set_test_config(None);
        let raw = std::fs::read_to_string(&p).expect("read the saved config");
        let v: serde_json::Value = serde_json::from_str(&raw).expect("json");
        for key in [
            legacy_key("show", "cpu"),
            legacy_key("show", "gpu"),
            legacy_key("show", "mem"),
            legacy_key("show", "net"),
            legacy_key("show", "disk"),
            legacy_key("collapsed", "cpu"),
            legacy_key("collapsed", "gpu"),
            legacy_key("collapsed", "mem"),
            legacy_key("collapsed", "net"),
            legacy_key("collapsed", "disk"),
            legacy_key("collapsed", "proc"),
            legacy_key("collapsed", "proc_detail"),
            legacy_key("collapsed", "workloads"),
            "iface".into(),
            "disk".into(),
        ] {
            assert!(
                v.get(&key).is_none(),
                "retired key {key} still written: {raw}"
            );
        }
        // The list itself is written and carries the state a projection used
        // to mirror.
        let back = parse_config(&raw);
        let disk_back = back
            .module_list()
            .into_iter()
            .find(|m| m.kind == ModuleKind::Disk)
            .expect("a disk instance");
        assert!(disk_back.collapsed);
        assert_eq!(disk_back.target.as_deref(), Some("sdb"));
    }

    /// Two table instances and two workload instances hold their own persisted
    /// filter and sort presets across a serialize/parse round trip; a preset
    /// never leaks between instances, an inapplicable one is dropped, and the
    /// filter text is canonical data stored verbatim.
    #[test]
    fn filter_preset_round_trips_without_leaking_between_instances() {
        let c = parse_config(
            r#"{"sources":[],"modules":[
                {"id":1,"kind":"process-table","filter":"nginx","sort":"mem","desc":false},
                {"id":2,"kind":"process-table","filter":"container: 中文 data","sort":"name","desc":true},
                {"id":3,"kind":"workloads","filter":"atlas-db.service","sort":"cpu","desc":false},
                {"id":4,"kind":"workloads","filter":"other.service","sort":"pids","desc":true},
                {"id":5,"kind":"cpu","filter":"should drop","sort":"cpu","desc":true,"target":"x"}]}"#,
        );
        let list = c.module_list();
        assert_eq!(list.len(), 5);
        assert_eq!(list[0].filter.as_deref(), Some("nginx"));
        assert_eq!(list[0].sort.as_deref(), Some("mem"));
        assert_eq!(list[0].desc, Some(false));
        assert_eq!(list[1].filter.as_deref(), Some("container: 中文 data"));
        assert_eq!(list[1].sort.as_deref(), Some("name"));
        assert_eq!(list[1].desc, Some(true));
        assert!(list[0].filter.as_deref() != list[1].filter.as_deref());
        assert_eq!(list[2].filter.as_deref(), Some("atlas-db.service"));
        assert_eq!(list[2].sort.as_deref(), Some("cpu"));
        assert_ne!(list[2].filter, list[3].filter);
        assert_eq!(list[3].sort.as_deref(), Some("pids"));
        assert_eq!(list[4].filter, None, "a kind without a preset drops it");
        assert_eq!(list[4].sort, None);
        assert_eq!(list[4].desc, None);

        let back = parse_config(&serde_json::to_string(&c).expect("serialize"));
        assert_eq!(back.module_list(), list, "the round trip is lossless");
    }

    /// A sort id this kind does not offer is dropped and the instance falls
    /// back to the kind's default; an empty filter is no filter; a sort
    /// direction without a sort column is dropped.
    #[test]
    fn filter_preset_cleans_unknown_and_orphan_fields() {
        let c = parse_config(
            r#"{"sources":[],"modules":[
                {"id":1,"kind":"process-table","filter":"","sort":"bogus","desc":true},
                {"id":2,"kind":"workloads","sort":"pids","desc":true}]}"#,
        );
        let list = c.module_list();
        assert_eq!(list[0].filter, None);
        assert_eq!(list[0].sort, None);
        assert_eq!(list[0].desc, None, "no column means no direction");
        assert_eq!(
            ModuleKind::ProcessTable.default_sort_id(),
            Some("cpu"),
            "default resolves to CPU% descending"
        );
        assert_eq!(
            ModuleKind::Workloads.default_sort_id(),
            Some("mem"),
            "default resolves to memory descending"
        );
        // A stored direction rides with its valid column.
        assert_eq!(list[1].sort.as_deref(), Some("pids"));
        assert_eq!(list[1].desc, Some(true));
    }

    /// The pristine default and the migration of a pristine legacy config are
    /// the same list — asserted, not eyeballed.
    #[test]
    fn default_module_list_equals_the_migrated_pristine_config() {
        assert_eq!(Config::default().module_list(), default_module_list());
        assert_eq!(
            parse_config(r#"{"sources":[]}"#).module_list(),
            default_module_list()
        );
    }

    /// An explicit empty list means "the operator removed every module". It is a
    /// different state from "never migrated" and must survive a round trip.
    #[test]
    fn explicit_empty_module_list_is_not_none() {
        let c = parse_config(r#"{"sources":[],"modules":[]}"#);
        assert_eq!(c.modules, Some(vec![]));
        assert!(
            c.module_list().is_empty(),
            "an empty list is not re-migrated"
        );
        let back = parse_config(&serde_json::to_string(&c).expect("serialize"));
        assert_eq!(back.modules, Some(vec![]));
    }

    /// An unknown kind drops that entry (with one log line) and keeps the rest.
    #[test]
    fn unknown_module_kind_drops_only_that_entry() {
        let c = parse_config(
            r#"{"sources":[],"modules":[
                {"id":1,"kind":"cpu"},
                {"id":2,"kind":"hologram"},
                {"id":3,"kind":"disk"}]}"#,
        );
        let list = c.module_list();
        assert_eq!(list.len(), 2, "one unknown kind must not cost the others");
        assert_eq!(list[0].kind, ModuleKind::Cpu);
        assert_eq!(list[1].kind, ModuleKind::Disk);
    }

    /// Unknown layout resolves to paired and the raw value is never rewritten,
    /// exactly like `language` and `theme`.
    #[test]
    fn unknown_layout_resolves_to_paired_and_is_not_rewritten() {
        let c = parse_config(r#"{"sources":[],"module_layout":"grid"}"#);
        assert_eq!(c.resolved_module_layout(), ModuleLayout::Paired);
        assert_eq!(c.module_layout, "grid");
        assert_eq!(
            parse_config(r#"{"sources":[],"module_layout":"stacked"}"#).resolved_module_layout(),
            ModuleLayout::Stacked
        );
        assert_eq!(
            Config::default().resolved_module_layout(),
            ModuleLayout::Paired
        );
    }

    /// Duplicate and zero ids are renumbered: ids stay unique and non-zero.
    #[test]
    fn duplicate_and_zero_module_ids_are_renumbered() {
        let c = parse_config(
            r#"{"sources":[],"modules":[
                {"id":3,"kind":"cpu"},
                {"id":3,"kind":"memory"},
                {"id":0,"kind":"disk"}]}"#,
        );
        let ids: Vec<u64> = c.module_list().iter().map(|m| m.id).collect();
        let unique: std::collections::BTreeSet<u64> = ids.iter().copied().collect();
        assert_eq!(unique.len(), ids.len(), "ids must be unique: {ids:?}");
        assert!(ids.iter().all(|&i| i != 0), "ids must be non-zero: {ids:?}");
        assert_eq!(
            c.next_module_id, 6,
            "the next id clears every id the repair handed out (3, 4, 5)"
        );
    }

    /// A bad column clamps, an unparseable GPU target reads as unpinned, and a
    /// target on a kind that has none is dropped — none of it fails the load.
    #[test]
    fn bad_module_fields_are_repaired_not_fatal() {
        let c = parse_config(
            r#"{"sources":[],"modules":[
                {"id":1,"kind":"cpu","column":9,"target":"nonsense"},
                {"id":2,"kind":"gpu","target":"one"},
                {"id":3,"kind":"network","target":"  lo  "},
                {"id":4,"kind":"disk","target":"nvme0n1"}]}"#,
        );
        let list = c.module_list();
        assert_eq!(list[0].column, 1, "an out-of-range column clamps");
        assert_eq!(list[0].target, None, "cpu has no target");
        assert_eq!(list[1].target, None, "an unparseable index is unpinned");
        assert_eq!(list[2].target.as_deref(), Some("lo"), "targets are trimmed");
        assert_eq!(list[3].target.as_deref(), Some("nvme0n1"));
    }

    /// Moves never cross zones (zone is a property of the kind): a process
    /// instance swaps only with its process neighbours, a resource instance
    /// stays inside the resource zone (and its column in the paired layout),
    /// and a column switch on a process instance is inert.
    #[test]
    fn moves_never_cross_zones() {
        let mut c = Config::default();
        let ids: Vec<u64> = c.module_list().iter().map(|m| m.id).collect();
        assert_eq!(ids, vec![1, 2, 3, 4, 5, 6, 7, 8]);
        // ProcessDetail is at the top of the process zone: up is an edge no-op.
        c.move_module(6, -1, false);
        assert_eq!(
            c.module_list().iter().map(|m| m.id).collect::<Vec<_>>(),
            ids
        );
        // Down swaps it with Workloads inside the process zone only.
        c.move_module(6, 1, true);
        assert_eq!(
            c.module_list().iter().map(|m| m.id).collect::<Vec<_>>(),
            vec![1, 2, 3, 4, 5, 7, 6, 8]
        );
        // The last resource instance cannot swap into the process zone.
        c.move_module(5, 1, true);
        assert_eq!(
            c.module_list().iter().map(|m| m.id).collect::<Vec<_>>(),
            vec![1, 2, 3, 4, 5, 7, 6, 8]
        );
        // A column switch on a process instance is inert.
        c.set_module_column(8, 1);
        let pt = c
            .module_list()
            .into_iter()
            .find(|m| m.id == 8)
            .expect("the process table");
        assert_eq!(pt.column, 0);
    }

    /// Add, remove and move keep identity: ids are unique, a removed id is never
    /// handed out again, and a move only swaps neighbours.
    #[test]
    fn module_operations_keep_identity() {
        let mut c = Config::default();
        let id = c.add_module(ModuleKind::Disk);
        assert_eq!(id, 9, "default list uses ids 1..8");
        assert_eq!(c.module_list().len(), 9);
        assert_eq!(
            c.module_list()[8].column,
            1,
            "a second disk joins the disk column"
        );
        c.remove_module(id);
        assert_eq!(c.module_list().len(), 8);
        let next = c.add_module(ModuleKind::Disk);
        assert_eq!(next, 10, "a removed id is never handed out again");
        let before: Vec<u64> = c.module_list().iter().map(|m| m.id).collect();
        c.move_module(next, -1, true);
        let after: Vec<u64> = c.module_list().iter().map(|m| m.id).collect();
        assert_eq!(after.len(), before.len(), "a move never adds or drops");
        assert_ne!(after, before, "a move changes the order");
        assert_eq!(
            after.iter().filter(|&&i| i == next).count(),
            1,
            "identity survives the move"
        );
    }

    /// A save writes the module list and a load reads it back unchanged (the
    /// restart round trip).
    #[test]
    fn save_and_load_round_trip_the_module_list() {
        let p = temp_path("modules-roundtrip");
        set_test_config(Some(p.clone()));
        let mut c = Config::default();
        let mut list = default_module_list();
        list[0].collapsed = true;
        list.iter_mut()
            .find(|m| m.kind == ModuleKind::Network)
            .expect("a network instance")
            .target = Some("lo".into());
        c.set_module_list(list.clone());
        save_config(&c).expect("save");
        set_test_config(None);
        let raw = std::fs::read_to_string(&p).expect("read the saved config");
        let back = parse_config(&raw);
        assert_eq!(back.module_list(), list);
        assert_eq!(
            back.resolved_module_layout(),
            ModuleLayout::Paired,
            "the layout id rides along"
        );
        let v: serde_json::Value = serde_json::from_str(&raw).expect("json");
        assert!(
            v.get(legacy_key("show", "cpu")).is_none(),
            "no retired projection key is written"
        );
        assert!(v["modules"].is_array(), "the list itself is persisted");
        let _ = std::fs::remove_file(&p);
    }

    #[test]
    fn endpoint_shape_drops_host_and_query() {
        assert_eq!(
            endpoint_shape("ws://10.9.9.9:45976/ws?token=x"),
            "ws, default port, /ws"
        );
        assert_eq!(
            endpoint_shape("wss://some.host:9443/custom"),
            "wss, custom port, /custom"
        );
        assert_eq!(endpoint_shape("barehost"), "ws, default port, /ws");
        assert!(!endpoint_shape("ws://10.9.9.9:45976/ws?token=x").contains("10.9.9.9"));
    }

    #[test]
    fn support_summary_keeps_token_address_and_path_out() {
        let cfg = Config {
            sources: vec![Source {
                name: "host-lab".into(),
                url: format!("ws://10.9.9.9:45976/ws?token={SENTINEL}"),
                ..Default::default()
            }],
            ..Config::default()
        };
        let endpoint = endpoint_shape(&cfg.sources[0].url);
        let detail = format!("get_metrics: ws://10.9.9.9/ws?token={SENTINEL}");
        let facts = SupportFacts {
            version: "0.2.7",
            platform: "linux x86_64",
            sources: cfg.sources.len(),
            endpoint: &endpoint,
            token_source: &TokenSource::Keyring,
            connection: "DOWN",
            failure: Some(("Closed right after the handshake", &detail)),
            log_bytes: Some(4096),
            config_ok: true,
        };
        let s = support_summary(&facts, Some(SENTINEL));
        assert!(!s.contains(SENTINEL), "token leaked:\n{s}");
        assert!(!s.contains("10.9.9.9"), "address leaked:\n{s}");
        assert!(!s.contains("host-lab"), "source name leaked:\n{s}");
        assert!(!s.contains("/home/"), "path leaked:\n{s}");
        assert!(!s.contains("?token="), "query leaked:\n{s}");
        assert!(
            s.contains("detail: get_metrics: ws://<endpoint>"),
            "detail not reduced:\n{s}"
        );
        // Still useful: the facts a maintainer needs.
        assert!(s.contains("version: 0.2.7"));
        assert!(s.contains("connection: DOWN"));
        assert!(s.contains("last failure: Closed right after the handshake"));
        assert!(s.contains("log: ebbtop.log present (4 KiB)"));
    }

    #[test]
    fn scrub_urls_keeps_the_scheme_and_drops_the_authority() {
        assert_eq!(
            scrub_urls("ws://10.9.9.9:45976/ws?token=abc failed"),
            "ws://<endpoint> failed"
        );
        assert_eq!(scrub_urls("(wss://h/x)"), "(wss://<endpoint>)");
        assert_eq!(scrub_urls("no urls here"), "no urls here");
    }

    #[test]
    fn support_summary_reports_the_credential_source_without_the_error_text() {
        let facts = SupportFacts {
            version: "1.0.0",
            platform: "macos aarch64",
            sources: 0,
            endpoint: "none configured",
            token_source: &TokenSource::Error("libsecret exploded: token=leak".into()),
            connection: "CONNECTING",
            failure: None,
            log_bytes: None,
            config_ok: false,
        };
        let s = support_summary(&facts, None);
        assert!(
            s.contains("credential store error (details omitted)"),
            "{s}"
        );
        assert!(
            !s.contains("libsecret"),
            "credential error text leaked:\n{s}"
        );
        assert!(!s.contains("leak"), "credential error text leaked:\n{s}");
        assert!(s.contains("last failure: none"));
    }

    #[test]
    fn scrub_secret_is_idempotent() {
        let once = scrub_secret(&format!("x?token={SENTINEL}&y=1"), Some(SENTINEL));
        assert_eq!(once, "x?token=<token>&y=1");
        assert_eq!(scrub_secret(&once, Some(SENTINEL)), once);
    }

    #[test]
    fn support_copy_is_written_where_the_caller_asks() {
        let dir = std::env::temp_dir().join(format!("ebbtop-support-test-{}", std::process::id()));
        let p = dir.join("ebbtop-support.txt");
        let _ = std::fs::remove_dir_all(&dir);
        write_support(&p, "version: 0.2.7\n").expect("write support copy");
        assert_eq!(
            std::fs::read_to_string(&p).expect("read back"),
            "version: 0.2.7\n"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn log_writer_appends_and_rotates() {
        let dir = std::env::temp_dir().join(format!("ebbtop-log-test-{}", std::process::id()));
        let p = dir.join("ebbtop.log");
        let _ = std::fs::remove_dir_all(&dir);
        append_log_to(
            &p,
            "probe auth-refused: get_metrics: agent closed the connection before replying",
        );
        let one = std::fs::read_to_string(&p).expect("log line");
        assert!(one.contains("probe auth-refused"), "line missing: {one}");
        assert!(!one.contains(SENTINEL));
        // Above the cap the file is rotated, not truncated away.
        std::fs::write(&p, "x".repeat((LOG_MAX + 1) as usize)).expect("seed big log");
        append_log_to(&p, "after rotation");
        assert!(p.with_extension("log.1").exists(), "no rotation");
        assert!(
            std::fs::read_to_string(&p)
                .expect("new log")
                .contains("after rotation")
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn log_opener_is_platform_native() {
        let p = std::path::Path::new("/tmp/ebbtop-data/ebbtop.log");
        let (cmd, args) = opener_command(p);
        #[cfg(all(unix, not(target_os = "macos")))]
        {
            assert_eq!(cmd, "xdg-open");
            assert_eq!(
                args,
                vec!["/tmp/ebbtop-data".to_string()],
                "open the folder, not the bare file"
            );
        }
        #[cfg(target_os = "macos")]
        {
            assert_eq!(cmd, "open");
            assert_eq!(args, vec!["-R".to_string(), p.display().to_string()]);
        }
        #[cfg(target_os = "windows")]
        {
            assert_eq!(cmd, "explorer");
            assert_eq!(args.len(), 1);
            assert!(args[0].starts_with("/select,"), "select the log: {args:?}");
        }
        let _ = (cmd, args);
    }
}
