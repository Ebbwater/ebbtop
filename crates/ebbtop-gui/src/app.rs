//! The window. Reads shared `State`, which the client task updates.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::time::Duration;

use ebbtop_core::client::{self, ClientConfig};
use ebbtop_core::history::{Conn, NetRate, ObservationsStatus, Point, Ring, State};
#[cfg(not(feature = "store"))]
use ebbtop_core::update as core_update;
use ebbtop_core::view::{self, SortKey};
use ebbtop_core::wire::{KillJob, KillSignal, SpikeIdentity, SpikeObservations};
use egui::{Color32, RichText, Ui};
use egui_extras::{Column, TableBuilder};
use tokio::sync::mpsc;

#[cfg(not(feature = "store"))]
use crate::agent_upgrade;
use crate::connection::{self as setup, CredentialWrite, ProbeResult, Probes, TestedInput};
use crate::discovery::{self, PairAction, PairOutcome, Pairing};
use crate::l10n::{self, Key, Locale};
use crate::store::{self, Config, TokenSource};
#[cfg(not(feature = "store"))]
use crate::update::{self, UpdateCheck, UpdateStatus};
use crate::version;
use crate::widgets as w;

const STALE_MS: i64 = 2000;

/// The Settings chord: `⌘,` on macOS, `Ctrl+,` everywhere else — one constant
/// for both, because `Modifiers::COMMAND` is documented as exactly that split
/// (the same modifier egui's own zoom chords use). Consumed with
/// `consume_shortcut`, so the keystroke never also reaches a focused text field
/// as a character.
const OPEN_SETTINGS: egui::KeyboardShortcut =
    egui::KeyboardShortcut::new(egui::Modifiers::COMMAND, egui::Key::Comma);

/// How the Settings chord is written on the platform the window runs on.
/// Canonical, never translated: it names the keys the user has to press.
fn settings_chord(ctx: &egui::Context) -> &'static str {
    if ctx.os().is_mac() { "⌘," } else { "Ctrl+," }
}

/// Map sample-time gap intervals to slot ranges in the currently drawn
/// window. A gap longer than the window has no points in view and is left out
/// rather than drawn across the whole graph.
fn gap_bands(times: &[u64], gaps: &[(u64, u64)], slots: usize) -> Vec<(usize, usize)> {
    let n = times.len().min(slots);
    if n == 0 {
        return Vec::new();
    }
    let shown = &times[times.len() - n..];
    let mut out = Vec::new();
    for &(from, to) in gaps {
        let Some(start) = shown.iter().position(|t| *t >= from) else {
            continue;
        };
        let Some(end) = shown.iter().rposition(|t| *t <= to) else {
            continue;
        };
        if end >= start {
            out.push((slots - n + start, slots - n + end + 1));
        }
    }
    out
}

fn gaps_of(st: &State) -> Vec<(u64, u64)> {
    st.gaps.iter().copied().collect()
}

fn point_times(points: &[Point]) -> Vec<u64> {
    points.iter().map(|p| p.0).collect()
}

/// Prefer a resolved container name over `libpod-<id>`. The full id stays in
/// the hover text alongside the image.
///
/// A container the agent could not resolve keeps its short-id label. When the
/// agent *did* answer (a non-empty label map) and this id is absent from it, the
/// hover says so explicitly: the container is probably gone from the runtime
/// since the last 30 s refresh, and a bare label would read as "this is a
/// container named libpod-…". With no label map at all — an agent that predates
/// the call, or a host with no container runtime — there is nothing to report
/// and the hover stays empty, which is today's behaviour.
fn workload_display(key: &str, st: &State, loc: Locale) -> (String, String) {
    let Some(id) = key.strip_prefix("libpod-") else {
        return (view::workload_label(key), String::new());
    };
    if let Some(label) = st.container_labels.get(id)
        && !label.name.is_empty()
    {
        let mut hover = id.to_string();
        if !label.image.is_empty() {
            hover.push_str(&format!(" ({})", label.image));
        }
        if let Some(created) = view::created_date(label.created) {
            hover.push_str(" · ");
            hover.push_str(&l10n::fmt(loc, Key::HoverContainerCreated, &[&created]));
        }
        return (label.name.clone(), hover);
    }
    if st.container_labels.is_empty() {
        (view::workload_label(key), String::new())
    } else {
        (
            view::workload_label(key),
            format!("{id} · {}", l10n::text(loc, Key::HoverUnresolvedContainer)),
        )
    }
}

/// The workload a process row belongs to, for the detail inspector. `None` for
/// the host itself: the pane already shows a hostname, so an extra "(host)"
/// token is noise. A container resolves to its name, everything else to the
/// same compact unit/scope label the tables use.
fn workload_fact(cgroup: &str, st: &State, loc: Locale) -> Option<(String, String)> {
    let key = view::workload_key(cgroup);
    if key.is_empty() {
        return None;
    }
    Some(workload_display(&key, st, loc))
}

/// The GPU box is omitted entirely on hosts without a usable GPU.
/// Does the host report at least one GPU? A GPU module draws no panel at all
/// without one (today's behaviour), so the zone must not reserve its slot.
fn has_gpu(st: &State) -> bool {
    st.metrics
        .as_ref()
        .and_then(|m| m.gpus.as_ref())
        .is_some_and(|g| !g.is_empty())
}

/// Localized name of a module kind. Reuses the panels' existing keys: a second
/// set of "CPU" / "Memory" strings would only drift from the panel titles.
fn module_name(loc: Locale, kind: store::ModuleKind) -> &'static str {
    match kind {
        store::ModuleKind::Cpu => l10n::text(loc, Key::PanelCpu),
        store::ModuleKind::Gpu => l10n::text(loc, Key::PanelGpu),
        store::ModuleKind::Memory => l10n::text(loc, Key::PanelMem),
        store::ModuleKind::Network => l10n::text(loc, Key::PanelNet),
        store::ModuleKind::Disk => l10n::text(loc, Key::PanelDisk),
        store::ModuleKind::ProcessDetail => l10n::text(loc, Key::PanelTitleProcDetail),
        store::ModuleKind::Workloads => l10n::text(loc, Key::PanelTitleWorkloads),
        store::ModuleKind::ProcessTable => l10n::text(loc, Key::PanelTitleProc),
        // Not a drawn kind: the zone returns before using a name for it.
        store::ModuleKind::Unknown => "",
    }
}

/// Canonical ids for the process table's sort columns. `config.json` stores
/// these ASCII ids, never a localized header, exactly like `ModuleKind::id`.
fn proc_sort_id(key: SortKey) -> &'static str {
    match key {
        SortKey::Pid => "pid",
        SortKey::Name => "name",
        SortKey::User => "user",
        SortKey::State => "state",
        SortKey::Cpu => "cpu",
        SortKey::Mem => "mem",
        SortKey::IoRead => "io_read",
        SortKey::IoWrite => "io_write",
        SortKey::Workload => "workload",
        SortKey::Gpu => "gpu",
        SortKey::GpuVram => "gpu_vram",
    }
}

fn proc_sort_from_id(raw: &str) -> Option<SortKey> {
    match raw {
        "pid" => Some(SortKey::Pid),
        "name" => Some(SortKey::Name),
        "user" => Some(SortKey::User),
        "state" => Some(SortKey::State),
        "cpu" => Some(SortKey::Cpu),
        "mem" => Some(SortKey::Mem),
        "io_read" => Some(SortKey::IoRead),
        "io_write" => Some(SortKey::IoWrite),
        "workload" => Some(SortKey::Workload),
        "gpu" => Some(SortKey::Gpu),
        "gpu_vram" => Some(SortKey::GpuVram),
        _ => None,
    }
}

fn wl_sort_id(key: view::WorkloadSortKey) -> &'static str {
    match key {
        view::WorkloadSortKey::Name => "name",
        view::WorkloadSortKey::Pids => "pids",
        view::WorkloadSortKey::Cpu => "cpu",
        view::WorkloadSortKey::Mem => "mem",
        view::WorkloadSortKey::IoRead => "io_read",
        view::WorkloadSortKey::IoWrite => "io_write",
    }
}

fn wl_sort_from_id(raw: &str) -> Option<view::WorkloadSortKey> {
    match raw {
        "name" => Some(view::WorkloadSortKey::Name),
        "pids" => Some(view::WorkloadSortKey::Pids),
        "cpu" => Some(view::WorkloadSortKey::Cpu),
        "mem" => Some(view::WorkloadSortKey::Mem),
        "io_read" => Some(view::WorkloadSortKey::IoRead),
        "io_write" => Some(view::WorkloadSortKey::IoWrite),
        _ => None,
    }
}

/// Resolve one process-table instance's persisted sort preset: the current
/// behaviour when nothing is stored is CPU% descending.
fn proc_sort_preset(m: &store::ModuleEntry) -> (SortKey, bool) {
    let key = m
        .sort
        .as_deref()
        .and_then(proc_sort_from_id)
        .unwrap_or_else(|| {
            m.kind
                .default_sort_id()
                .and_then(proc_sort_from_id)
                .unwrap_or(SortKey::Cpu)
        });
    let desc = m.desc.unwrap_or_else(|| default_desc(key));
    (key, desc)
}

/// Resolve one workload-roll-up instance's persisted sort preset: the current
/// behaviour when nothing is stored is memory descending.
fn wl_sort_preset(m: &store::ModuleEntry) -> (view::WorkloadSortKey, bool) {
    let key = m
        .sort
        .as_deref()
        .and_then(wl_sort_from_id)
        .unwrap_or_else(|| {
            m.kind
                .default_sort_id()
                .and_then(wl_sort_from_id)
                .unwrap_or(view::WorkloadSortKey::Mem)
        });
    let desc = m.desc.unwrap_or_else(|| default_desc_workload(key));
    (key, desc)
}

/// Does a host-reported disk name satisfy a pinned target? Either side may carry
/// the leading `/dev/` (the agent reports bare device names, a hand-written
/// target may not), and a blank target matches nothing.
fn disk_matches(name: &str, target: &str) -> bool {
    let t = target.trim();
    !t.is_empty() && name.trim_start_matches("/dev/") == t.trim_start_matches("/dev/")
}

/// Why the detail pane's Kill action is unavailable for one row, or `Ok(())`
/// when it is offered. Read-only wins over the row-level reasons: it applies
/// to every process on the host, and a read-only session never puts `kill:`
/// on the wire at all, so the control is disabled with that reason instead of
/// collecting a refusal the user would read as a failure.
fn kill_gate(user: &str, start_time_ms: u64, read_only: bool) -> Result<(), Key> {
    if read_only {
        return Err(Key::KillReadOnly);
    }
    if view::is_root_owned(user) {
        return Err(Key::KillRootOwned);
    }
    // 0 = the agent did not report a start time (unpatched build): there is
    // no PID-reuse guard, so there is no kill.
    if start_time_ms == 0 {
        return Err(Key::KillNoStartTimes);
    }
    Ok(())
}

/// Disk shown in the disk I/O graphs: the pinned name while it carries
/// data, else the busiest disk by last read+write rate (name tiebreak).
/// None while no disk has data.
fn pick_disk<'a>(io: &'a HashMap<String, Ring<NetRate>>, pinned: Option<&str>) -> Option<&'a str> {
    if let Some(p) = pinned.filter(|p| io.contains_key(*p)) {
        return io.get_key_value(p).map(|(k, _)| k.as_str());
    }
    io.iter()
        .max_by(|a, b| {
            let sa = a.1.last().map(|r| r.rx_bps + r.tx_bps).unwrap_or(0.0);
            let sb = b.1.last().map(|r| r.rx_bps + r.tx_bps).unwrap_or(0.0);
            // max_by keeps the last maximum on ties; reversing the name
            // comparison makes the smallest name win, like the old sort.
            sa.partial_cmp(&sb)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then(b.0.cmp(a.0))
        })
        .map(|(k, _)| k.as_str())
}

/// Pure selection move for Up/Down (keyboard). `idx` indexes into `rows`.
fn move_selection(
    rows: &[ebbtop_core::wire::Process],
    idx: &[usize],
    selected: Option<u32>,
    up: bool,
) -> Option<u32> {
    if idx.is_empty() {
        return None;
    }
    let pos = selected.and_then(|pid| idx.iter().position(|&ri| rows[ri].pid == pid));
    let next = match (pos, up) {
        (Some(i), true) => i.saturating_sub(1),
        (Some(i), false) => (i + 1).min(idx.len() - 1),
        (None, true) => idx.len() - 1,
        (None, false) => 0,
    };
    Some(rows[idx[next]].pid)
}

/// Default direction for a freshly clicked process-table sort header: numbers
/// start high-first, text starts A-Z.
fn default_desc(key: SortKey) -> bool {
    matches!(
        key,
        SortKey::Cpu
            | SortKey::Mem
            | SortKey::IoRead
            | SortKey::IoWrite
            | SortKey::Gpu
            | SortKey::GpuVram
    )
}

/// Same rule for the Workloads pane: CPU%, MEM%/MEM and the PID count start
/// high-first; the workload name starts A-Z.
fn default_desc_workload(key: view::WorkloadSortKey) -> bool {
    matches!(
        key,
        view::WorkloadSortKey::Cpu
            | view::WorkloadSortKey::Mem
            | view::WorkloadSortKey::Pids
            | view::WorkloadSortKey::IoRead
            | view::WorkloadSortKey::IoWrite
    )
}

/// Move the pinned row to the front of the already filtered and sorted index.
/// The pin is anchored on start time: a recycled pid with a different start
/// must not inherit it.
fn pinned_first(
    rows: &[ebbtop_core::wire::Process],
    idx: Vec<usize>,
    pin: Option<(u32, u64)>,
) -> Vec<usize> {
    let Some((pid, start)) = pin else {
        return idx;
    };
    let Some(pos) = idx
        .iter()
        .position(|&ri| rows[ri].pid == pid && rows[ri].start_time_ms == start)
    else {
        return idx;
    };
    let mut out = Vec::with_capacity(idx.len());
    out.push(idx[pos]);
    out.extend(
        idx.into_iter()
            .enumerate()
            .filter_map(|(i, ri)| (i != pos).then_some(ri)),
    );
    out
}

/// Phase 2 kill: snapshot of the confirmed target (name for the dialog,
/// pid + start time for the agent request).
#[derive(Debug, Clone)]
struct KillConfirm {
    pid: u32,
    name: String,
    start_time_ms: u64,
}

/// The width the Settings panes are designed for. They never demand more, and
/// shrink below it when the window is smaller (see `settings`).
const SETTINGS_WIDTH: f32 = 620.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SettingsTab {
    Sources,
    Display,
    Modules,
    Theme,
    Connection,
    /// Compiled out of Store builds: the MSIX is sealed and the Store owns
    /// updates, so there is no check state to show or button to press.
    #[cfg(not(feature = "store"))]
    Updates,
}

/// One pending edit of the dashboard module list, collected while the Modules
/// pane draws and applied once afterwards so the list is never mutated while it
/// is being iterated.
#[derive(Debug, Clone, PartialEq, Eq)]
enum ModuleEdit {
    Move(u64, i8),
    Column(u64, u8),
    Remove(u64),
    Target(u64, Option<String>),
    Add(store::ModuleKind),
    Reset,
}

/// First-run wizard state. Present while the user has no sources and has
/// not skipped; the Sources tab is the re-run path afterwards.
#[derive(Default)]
struct Onboard {
    name: String,
    url: String,
    token: String,
    msg: Option<String>,
    rx: Option<std::sync::mpsc::Receiver<Result<String, String>>>,
    testing: bool,
    /// Session record of this pane's connection Tests, keyed by
    /// [`TestedInput`]: the input a Test is in flight for and the inputs it
    /// passed for. Save is gated on a pass for exactly the current fields
    /// ([`setup::save_eligible`]); a pass for values the user has since edited
    /// (or for a host this pane no longer holds) can never unlock it.
    probes: Probes<TestedInput>,
    /// Last failed Test, classified: what happened and the next action.
    /// Never unlocks Save (only `probes` does); cleared at the next Test.
    failure: Option<client::Diagnosis>,
    /// Discovery step: the scan controls and the agents it found.
    discovery: discovery::Discovery,
    /// Pairing-code step: present while the user is pairing one host.
    pair: Option<discovery::Pairing>,
    /// Token issued by a successful `/pair`, already written to the per-host
    /// credential store. It stands in for the token field, so the secret is
    /// never rendered; editing the token field releases it.
    issued: Option<String>,
    /// Source name the issued token was stored under (so a later rename can
    /// drop the stale entry).
    issued_name: Option<String>,
    /// Scope the `/pair` reply declared for `issued`. Carried to the saved
    /// source so a paired read-only host is never asked for detail or a kill.
    issued_scope: client::Scope,
}

impl std::fmt::Debug for Onboard {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Never the typed token or the pairing-issued one: a debug print can
        // reach a log (same rule as `Pairing`/`PairOutcome` in discovery.rs).
        f.debug_struct("Onboard")
            .field("name", &self.name)
            .field("url", &self.url)
            .field("token", &(!self.token.is_empty()).then_some("***"))
            .field("msg", &self.msg)
            .field("testing", &self.testing)
            .field("probes", &self.probes)
            .field("failure", &self.failure)
            .field("discovery", &self.discovery)
            .field("pair", &self.pair)
            .field("issued", &self.issued.as_ref().map(|_| "***"))
            .field("issued_name", &self.issued_name)
            .finish()
    }
}

/// Record that the wizard's Test is in flight for these exact fields. The
/// result can only ever be recorded against this identity, which is what keeps
/// an edit made while the Test runs from being covered by it.
fn start_onboard_probe(ob: &mut Onboard, name: &str, url: &str, token: &str) {
    ob.probes.start(TestedInput::new(name, url, token));
}

impl Onboard {
    /// The credential Test/Save will use: what the user typed if they typed
    /// anything, else the token a pairing exchange issued. Keeping the paired
    /// token out of the field means it is never rendered, and typing a token
    /// still overrides it (the field is the user's latest instruction).
    fn effective_token(&self) -> String {
        let typed = client::clean_token(&self.token);
        if typed.is_empty() {
            self.issued.clone().unwrap_or_default()
        } else {
            typed
        }
    }

    /// The pane has been pointed at a different host than the one a Test is in
    /// flight for (a discovered agent was picked, or a pairing exchange
    /// landed). Two layers, because either alone would let a completion
    /// surface against the wrong host:
    ///
    /// * the in-flight Test's channel is dropped, so a late result has no
    ///   reader and is never even looked at;
    /// * `reset` clears the record, so the poll's own guard (it reports only
    ///   when a settled result returns the input it was started for) refuses
    ///   anything that still arrives.
    fn take_new_host(&mut self) {
        self.rx = None;
        self.testing = false;
        self.probes.reset();
    }
}

/// Sizing outcome of one linked table. The two bodies scroll independently
/// and each keeps its own hover highlight, so nothing about hover is shared
/// between them; only the group frame links their layout.
/// `viewport` sizes the proc body cap.
struct LinkedTable {
    viewport: f32,
}

impl LinkedTable {
    const NONE: Self = Self { viewport: 0.0 };
}

/// The identity of one client session: which session started it, and the
/// selection generation it was admitted under.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct SessionTag {
    session: u64,
    generation: u64,
}

/// Where one client session publishes its events: the shared state, plus the
/// two counters that say whether this session is still the current one.
///
/// The generation is checked **inside** the state lock. The callback's cheap
/// pre-check can pass for host A, then a source switch can bump the generation
/// and reset the shared state while the callback waits for the lock; checking
/// again after the lock is held is what stops that late frame from becoming
/// the new host's version, arch or nonce.
struct SessionSink {
    shared: Arc<Mutex<State>>,
    session_seq: Arc<AtomicU64>,
    selection_generation: Arc<AtomicU64>,
    tag: SessionTag,
}

impl Clone for SessionSink {
    fn clone(&self) -> Self {
        Self {
            shared: self.shared.clone(),
            session_seq: self.session_seq.clone(),
            selection_generation: self.selection_generation.clone(),
            tag: self.tag,
        }
    }
}

impl SessionSink {
    /// True while this session and its selection generation are current.
    fn is_current(&self) -> bool {
        self.session_seq.load(Ordering::SeqCst) == self.tag.session
            && self.selection_generation.load(Ordering::SeqCst) == self.tag.generation
    }

    /// Apply one event, only if this session is still the current one. Returns
    /// true when the event was published.
    fn publish(&self, ev: client::Event, now_ms: u64) -> bool {
        let Ok(mut st) = self.shared.lock() else {
            return false;
        };
        // Re-checked under the lock: the pre-check raced with the switch.
        if !self.is_current() {
            return false;
        }
        st.apply(ev, now_ms);
        true
    }
}

pub struct App {
    cfg: Config,
    shared: Arc<Mutex<State>>,
    rt: Option<tokio::runtime::Runtime>,
    task: Option<tokio::task::JoinHandle<()>>,
    token: Option<String>,
    token_src: TokenSource,
    /// Proc panel chrome (title + filter + table header + margins), measured
    /// each frame so the proc body cap leaves room for it and the group does
    /// not overflow in a normal window.
    proc_chrome: f32,
    /// Scroll range of the workloads+proc group frame (0 when it all fits).
    group_scroll_max: f32,
    selected: Option<u32>,
    /// Pinned process row, anchored on `(pid, start_time_ms)` so PID reuse
    /// cannot inherit the pin. Session only, not persisted in config.
    pinned: Option<(u32, u64)>,
    /// Shared with the client task (`ClientConfig::detail_pid`): the GUI
    /// still owns `selected`; this mirrors it so the 1 s session loop can
    /// poll `get_process_metrics:<pid>` without a lock or a second loop.
    detail_pid: Arc<AtomicU32>,
    /// Shared with the client task (`ClientConfig::observations_requested`):
    /// the panel sets it for one fresh reply; the session clears it before
    /// sending, so an open panel is never a poll.
    spike_request: Arc<AtomicBool>,
    /// The on-demand spike-observations window. Its selection is keyed on
    /// `(boot_id, pid, start_ticks)`, so a recycled pid stays two rows and a
    /// refreshed reply cannot silently select the other incarnation.
    spikes_open: bool,
    spikes_was_open: bool,
    spike_selected: Option<(String, u32, u64)>,
    settings_open: bool,
    settings_tab: SettingsTab,
    /// The themes the picker offers: built-ins plus whatever loaded from the
    /// themes folder. Rebuilt by `reload_themes`, never per frame.
    themes: Vec<crate::theme::Theme>,
    /// Theme files that failed to load: (file name, problem). Rendered as one
    /// line each in the Theme pane; the app stays on the default palette.
    theme_errors: Vec<crate::theme::ThemeFileError>,
    /// Transient Theme-pane note: what a reload or a write did.
    theme_msg: Option<String>,
    url_edit: String,
    token_edit: String,
    settings_msg: Option<String>,
    source_name_edit: String,
    source_url_edit: String,
    /// Token typed in the Sources add row. Never rendered, never logged: it
    /// goes to the OS credential store under the new source's name and is
    /// cleared either way once `Add` has run.
    source_token_edit: String,
    source_msg: Option<String>,
    /// Sources tab: connection Tests this session, keyed by the normalized URL
    /// each Test ran against. Session-only by design (issue 39 comment): a
    /// persisted "verified" flag would survive a token rotation on the agent.
    /// Shown as the per-source "tested" mark; it no longer gates the Connection
    /// tab, which opens as soon as a source exists.
    source_probes: Probes<String>,
    /// Last failed Test for a saved source (Sources tab), classified.
    source_failure: Option<client::Diagnosis>,
    /// In-flight connection test (Settings Sources tab). Which source it was
    /// started for is `source_probes`' pending key, so a result is recorded
    /// against the URL that was probed, never against whichever source is
    /// active when it lands.
    test_rx: Option<std::sync::mpsc::Receiver<Result<String, String>>>,
    testing: bool,
    onboard: Option<Onboard>,
    kill_confirm: Option<KillConfirm>,
    kill_tx: Option<mpsc::UnboundedSender<KillJob>>,
    /// The pid the kill confirm's focus was already moved to. egui windows are
    /// not modal and never take focus on open, so the confirm requests focus on
    /// its own first control once (A-3, WCAG 2.4.3). Keyed by pid rather than a
    /// bool so a second confirm for another process focuses again, and so a
    /// dialog opened by a test or a replay path takes focus too.
    kill_focused_for: Option<u32>,
    /// True while the Settings window was open on the previous frame. The
    /// window requests focus on its first control on the frame it opens and
    /// not again, so Tab is not yanked back after the user has moved on.
    settings_was_open: bool,
    /// Local note shown in the status bar when no client reply exists
    /// (e.g. no runtime): "kill sent ..." or why the kill was not queued.
    kill_note: Option<String>,
    /// Source index chosen in the status-bar picker, applied after the
    /// frame's shared-state lock is released (see draw). The picker runs
    /// inside draw() while the lock is held; switching inline would
    /// re-lock the non-reentrant mutex on the same thread and wedge the
    /// UI forever. Settings/onboarding call use_active_source after the
    /// lock is dropped, so they are unaffected.
    pending_source: Option<usize>,
    /// Selection generation: bumped every time the active source is chosen.
    /// Every mirrored metric and every pushed-upgrade reply is tagged with the
    /// identity and generation it was admitted under, so an observation made
    /// for the previous host can never be read or acted on for the new one.
    /// Shared with the session task so the metrics callback can re-check the
    /// generation inside the state lock (see [`SessionSink`]).
    selection_generation: Arc<AtomicU64>,
    /// Bumped by every `start_client`. A client task whose session has been
    /// replaced drops its events instead of writing them into the new host's
    /// shared state, closing the late-frame race on a source switch.
    session_seq: Arc<AtomicU64>,
    /// Agent version from the latest metrics frame. Mirrored here so Settings
    /// can render it while draw() holds the shared-state lock for the frame.
    agent_version_seen: Option<String>,
    /// The host's architecture from the latest metrics frame (the additive
    /// `arch` field, 0.5.1). `None` from an agent that predates it, and then no
    /// pushed upgrade is attempted for that host.
    agent_arch_seen: Option<String>,
    /// The host's per-boot nonce from the latest metrics frame. After a push,
    /// a changed nonce with the old version is a restart on the previous
    /// version, not a slow upgrade.
    agent_boot_nonce_seen: Option<String>,
    /// Closes the notice's loop: one log line per host that reaches the target.
    agent_notice_watch: version::NoticeWatch,
    /// Newest release tag the updater fetched (`CheckOutcome::Available` /
    /// `UpToDate`), normalized to `vX.Y.Z`. Hosts are compared against this,
    /// never against this build. Absent from Store builds: there is no
    /// updater there, so the target is this build's own version.
    #[cfg(not(feature = "store"))]
    agent_target: Option<String>,
    /// The pushed upgrade: the five client states from the spec.
    #[cfg(not(feature = "store"))]
    agent_upgrade: agent_upgrade::AgentUpgrade,
    /// In-flight pushed upgrade worker (verified download, then POST), tagged
    /// with the selection that admitted it: a reply for a host the operator
    /// has since left is never applied to the selected host.
    #[cfg(not(feature = "store"))]
    upgrade_rx: Option<(
        agent_upgrade::Selection,
        std::sync::mpsc::Receiver<Result<agent_upgrade::Reply, String>>,
    )>,
    /// A 202 arrived: the agent is about to stop, so the session has to be
    /// dropped and reopened. Applied after the frame releases the lock.
    #[cfg(not(feature = "store"))]
    upgrade_reconnect: bool,
    /// Background release check (spec section 1) + update dialog state.
    /// Absent from Store builds (see `crates/ebbtop-gui/Cargo.toml`).
    #[cfg(not(feature = "store"))]
    update: UpdateCheck,
    #[cfg(not(feature = "store"))]
    update_open: bool,
    /// Launch + interval re-checks. True in the running app; false for
    /// harness-built apps so tests (which drive `start()` explicitly)
    /// never spawn the real GitHub fetch from `draw`.
    #[cfg(not(feature = "store"))]
    update_auto: bool,
    /// Settings > Sources: discovery for a new host, the code prompt it opens
    /// and a typed address for the manual path. Same flow as the wizard.
    pair_discovery: discovery::Discovery,
    pair_new: Option<discovery::Pairing>,
    pair_addr_edit: String,
    pair_msg: Option<String>,
    /// Whether the font license notice is open. It is its own window (opened
    /// from Settings > Display), so it stays readable independently of
    /// Settings and costs the Display tab no height.
    font_notice_open: bool,
    /// Locale the installed `FontDefinitions` were built for. `None` until the
    /// first frame installs them, so a test-built app (no `App::new`) still
    /// gets the bundled CJK faces. A locale switch reinstalls on the next
    /// frame; widget ids are positional, so nothing else has to move.
    fonts_locale: Option<Locale>,
    /// The top splitter changed `top_frac` since the last config write. The
    /// drag updates the fraction every frame (in memory) but the config write
    /// happens once, on release — not a JSON serialize + rename per frame.
    splitter_dirty: bool,
}

fn local_time(ms: u64) -> String {
    use chrono::TimeZone;
    match chrono::Local.timestamp_millis_opt(ms as i64) {
        chrono::LocalResult::Single(t) => t.format("%H:%M:%S").to_string(),
        _ => "--:--:--".into(),
    }
}

/// Unix seconds as local "2025-11-06 12:00". Zero means unknown.
fn local_datetime(s: u64) -> String {
    if s == 0 {
        return "--".into();
    }
    use chrono::TimeZone;
    match chrono::Local.timestamp_opt(s as i64, 0) {
        chrono::LocalResult::Single(t) => t.format("%Y-%m-%d %H:%M").to_string(),
        _ => "--".into(),
    }
}

/// Local wall-clock for a spike timestamp (ms). The recorder times are the
/// agent host's epoch milliseconds; a one-hour retention window makes
/// `HH:MM:SS` enough to place a gap or a sample.
fn spike_time(ms: i64) -> String {
    local_time(ms.max(0) as u64)
}

/// One identity's strongest peak, derived only from the two reported fields.
/// `None` from the agent means fewer than two usable samples, never a guess.
fn spike_peak_text(loc: Locale, id: &SpikeIdentity) -> String {
    match (id.peak_percent_one_core(), id.peak_elapsed_ms) {
        (Some(p), Some(e)) => l10n::fmt(loc, Key::SpikePeak, &[&format!("{p:.0}"), &e.to_string()]),
        _ => l10n::text(loc, Key::SpikePeakNone).to_string(),
    }
}

fn spike_span_text(loc: Locale, first: i64, last: i64) -> String {
    l10n::fmt(
        loc,
        Key::SpikeSpan,
        &[&spike_time(first), &spike_time(last)],
    )
}

/// One table row, named for a screen reader: process, the `(pid, start)`
/// identity, span, sample count and peak. The pid and start ticks are both
/// shown because the pair, not the pid, is the identity.
fn spike_row_text(loc: Locale, id: &SpikeIdentity) -> String {
    let pid = l10n::fmt(
        loc,
        Key::SpikePidStart,
        &[&id.pid.to_string(), &id.start_ticks.to_string()],
    );
    let span = spike_span_text(loc, id.first_ts_ms, id.last_ts_ms);
    let samples = l10n::fmt(loc, Key::SpikeSamples, &[&id.samples.to_string()]);
    let peak = spike_peak_text(loc, id);
    format!("{}\n{pid}  {span}  {samples}\n{peak}", id.comm)
}

/// Everything a successful reply reports, in the order a reader needs it:
/// status and bounds, coverage and gaps, truncation honesty, the strongest
/// peak (or why it cannot name one), then the per-incarnation table and the
/// selected identity's raw tail. Missing evidence is labelled, never filled.
fn draw_spike_data(
    ui: &mut Ui,
    loc: Locale,
    obs: &SpikeObservations,
    selected: &mut Option<(String, u32, u64)>,
) {
    let recording = if obs.recording_on() {
        Key::SpikeRecordingOn
    } else {
        Key::SpikeRecordingOff
    };
    ui.horizontal_wrapped(|ui| {
        ui.label(
            RichText::new(l10n::fmt(
                loc,
                Key::SpikeRecording,
                &[l10n::text(loc, recording)],
            ))
            .monospace()
            .strong()
            .color(if obs.recording_on() {
                w::ok()
            } else {
                w::dim()
            }),
        );
        if obs.bounds.max_span_ms > 0 || obs.bounds.max_bytes > 0 {
            ui.label(
                RichText::new(l10n::fmt(
                    loc,
                    Key::SpikeBounds,
                    &[
                        &view::age(obs.bounds.max_span_ms),
                        &view::bytes(obs.bounds.max_bytes),
                    ],
                ))
                .small()
                .monospace()
                .color(w::dim()),
            );
        }
    });
    match (obs.coverage.first_ts_ms, obs.coverage.last_ts_ms) {
        (Some(first), Some(last)) => {
            ui.label(
                RichText::new(l10n::fmt(
                    loc,
                    Key::SpikeCoverage,
                    &[
                        &spike_time(first),
                        &spike_time(last),
                        &obs.coverage.ticks.to_string(),
                    ],
                ))
                .small()
                .monospace()
                .color(w::dim()),
            );
        }
        _ => {
            ui.label(
                RichText::new(l10n::text(loc, Key::SpikeNoCoverage))
                    .small()
                    .color(w::dim()),
            );
        }
    }
    if !obs.coverage.gaps.is_empty() {
        ui.label(
            RichText::new(l10n::fmt(
                loc,
                Key::SpikeGaps,
                &[&obs.coverage.gaps.len().to_string()],
            ))
            .small()
            .color(w::warn()),
        );
        for gap in obs.coverage.gaps.iter().take(5) {
            ui.label(
                RichText::new(l10n::fmt(
                    loc,
                    Key::SpikeGapLine,
                    &[&spike_time(gap[0]), &spike_time(gap[1])],
                ))
                .small()
                .monospace()
                .color(w::warn()),
            );
        }
        if obs.coverage.gaps.len() > 5 {
            ui.label(
                RichText::new(l10n::fmt(
                    loc,
                    Key::SpikeGapMore,
                    &[(obs.coverage.gaps.len() - 5).to_string().as_str()],
                ))
                .small()
                .color(w::dim()),
            );
        }
    }
    if obs.records_truncated {
        ui.add(
            egui::Label::new(
                RichText::new(l10n::fmt(
                    loc,
                    Key::SpikeTruncated,
                    &[
                        &obs.records.len().to_string(),
                        &obs.records_total.to_string(),
                    ],
                ))
                .small()
                .color(w::warn()),
            )
            .wrap(),
        );
    }
    if obs.records_unreadable > 0 {
        ui.add(
            egui::Label::new(
                RichText::new(l10n::fmt(
                    loc,
                    Key::SpikeUnreadable,
                    &[&obs.records_unreadable.to_string()],
                ))
                .small()
                .color(w::warn()),
            )
            .wrap(),
        );
    }
    ui.separator();

    // The strongest peak, or an explicit "cannot establish a culprit". The
    // three reasons are kept apart: no rows, a tie, and fewer than two
    // samples (the 1 Hz blind spot), because they call for different reading.
    match obs.identities.first() {
        None => {
            let reason = if obs.recording_on() {
                Key::SpikeNoDataOn
            } else {
                Key::SpikeOffNoData
            };
            ui.label(
                RichText::new(l10n::text(loc, Key::SpikeNoCulprit))
                    .strong()
                    .color(w::warn()),
            );
            ui.add(
                egui::Label::new(
                    RichText::new(l10n::text(loc, reason))
                        .small()
                        .color(w::dim()),
                )
                .wrap(),
            );
        }
        Some(top) => match top.peak_delta_ticks {
            Some(delta)
                if obs
                    .identities
                    .iter()
                    .filter(|i| i.peak_delta_ticks == Some(delta))
                    .count()
                    > 1 =>
            {
                ui.label(
                    RichText::new(l10n::text(loc, Key::SpikeNoCulprit))
                        .strong()
                        .color(w::warn()),
                );
                ui.add(
                    egui::Label::new(
                        RichText::new(l10n::fmt(loc, Key::SpikeEqualPeaks, &[&delta.to_string()]))
                            .small()
                            .color(w::dim()),
                    )
                    .wrap(),
                );
            }
            Some(_) => {
                ui.add(
                    egui::Label::new(
                        RichText::new(l10n::fmt(
                            loc,
                            Key::SpikeCulprit,
                            &[
                                &spike_peak_text(loc, top),
                                &top.pid.to_string(),
                                &top.start_ticks.to_string(),
                            ],
                        ))
                        .strong()
                        .color(w::text()),
                    )
                    .wrap(),
                );
            }
            None => {
                ui.label(
                    RichText::new(l10n::text(loc, Key::SpikeNoCulprit))
                        .strong()
                        .color(w::warn()),
                );
                ui.label(
                    RichText::new(l10n::text(loc, Key::SpikePeakNone))
                        .small()
                        .color(w::dim()),
                );
            }
        },
    }

    ui.add_space(6.0);
    ui.label(
        RichText::new(l10n::fmt(
            loc,
            Key::SpikeIdentities,
            &[&obs.identities.len().to_string()],
        ))
        .strong()
        .color(w::text()),
    );
    ui.label(
        RichText::new(l10n::text(loc, Key::SpikeSelectHint))
            .small()
            .color(w::dim()),
    );
    let row_width = ui.available_width();
    let row_height = (ui.available_height() * 0.45).clamp(80.0, 240.0);
    egui::ScrollArea::vertical()
        .id_salt("spike-identities")
        .max_height(row_height)
        .show(ui, |ui| {
            for id in &obs.identities {
                let key = (id.boot_id.clone(), id.pid, id.start_ticks);
                let is_sel = selected.as_ref() == Some(&key);
                let text = spike_row_text(loc, id);
                let resp = ui.add(
                    egui::Button::new(RichText::new(text).monospace().color(if is_sel {
                        w::text()
                    } else {
                        w::dim()
                    }))
                    .selected(is_sel)
                    .frame(true)
                    .min_size(egui::vec2(row_width, 0.0)),
                );
                if resp.clicked() {
                    *selected = Some(key);
                }
            }
        });

    if let Some(key) = selected.clone()
        && let Some(id) = obs
            .identities
            .iter()
            .find(|i| i.boot_id == key.0 && i.pid == key.1 && i.start_ticks == key.2)
    {
        ui.separator();
        ui.label(
            RichText::new(l10n::text(loc, Key::SpikeDetails))
                .strong()
                .color(w::text()),
        );
        ui.label(
            RichText::new(l10n::fmt(loc, Key::SpikeComm, &[&id.comm]))
                .monospace()
                .color(w::text()),
        );
        ui.label(
            RichText::new(l10n::fmt(loc, Key::FactsWorkload, &[&id.workload]))
                .monospace()
                .color(w::dim()),
        );
        ui.label(
            RichText::new(l10n::fmt(
                loc,
                Key::SpikePidStart,
                &[&id.pid.to_string(), &id.start_ticks.to_string()],
            ))
            .monospace()
            .color(w::dim()),
        );
        ui.label(
            RichText::new(spike_span_text(loc, id.first_ts_ms, id.last_ts_ms))
                .monospace()
                .color(w::dim()),
        );
        ui.label(
            RichText::new(l10n::fmt(
                loc,
                Key::SpikeSamples,
                &[&id.samples.to_string()],
            ))
            .monospace()
            .color(w::dim()),
        );
        ui.label(
            RichText::new(spike_peak_text(loc, id))
                .monospace()
                .color(w::text()),
        );
        ui.label(
            RichText::new(l10n::fmt(
                loc,
                Key::SpikeRss,
                &[
                    &view::bytes(id.rss_kb_first.saturating_mul(1024)),
                    &view::bytes(id.rss_kb_last.saturating_mul(1024)),
                ],
            ))
            .monospace()
            .color(w::dim()),
        );
        let records: Vec<_> = obs
            .records
            .iter()
            .filter(|r| r.boot_id == key.0 && r.pid == key.1 && r.start_ticks == key.2)
            .collect();
        if records.is_empty() {
            ui.add(
                egui::Label::new(
                    RichText::new(l10n::text(loc, Key::SpikeNoRawRecords))
                        .small()
                        .color(w::dim()),
                )
                .wrap(),
            );
        } else {
            ui.label(
                RichText::new(l10n::fmt(
                    loc,
                    Key::SpikeRawRecords,
                    &[&records.len().to_string()],
                ))
                .strong()
                .color(w::text()),
            );
            egui::ScrollArea::vertical()
                .id_salt("spike-records")
                .max_height(150.0)
                .show(ui, |ui| {
                    for r in records.iter().rev().take(20) {
                        ui.label(
                            RichText::new(l10n::fmt(
                                loc,
                                Key::SpikeRecordLine,
                                &[
                                    &spike_time(r.ts_ms),
                                    &r.cpu_ticks.to_string(),
                                    &r.rss_kb.to_string(),
                                ],
                            ))
                            .small()
                            .monospace()
                            .color(w::dim()),
                        );
                    }
                });
            if records.len() > 20 {
                ui.label(
                    RichText::new(l10n::fmt(
                        loc,
                        Key::MoreCount,
                        &[(records.len() - 20).to_string().as_str()],
                    ))
                    .small()
                    .color(w::dim()),
                );
            }
        }
    }

    // Always stated, data or not: the recorder samples at 1 Hz, so a
    // sub-second spike can be absent even when recording is on and healthy.
    ui.add_space(4.0);
    ui.add(
        egui::Label::new(
            RichText::new(l10n::text(loc, Key::SpikeBlindSpot))
                .small()
                .color(w::dim()),
        )
        .wrap(),
    );
}

/// A classified connection failure, drawn in `locale`. Same shapes, colours and
/// wrapping as `widgets::error_block` (which stays for the out-of-scope
/// discovery pane): the headline and next action are chosen by the
/// `ProbeFailure` variant through `l10n` — never by matching English prose —
/// and `Diagnosis.detail`, the scrubbed raw error chain, is painted verbatim.
/// A free function rather than a method so the wizard can call it while it
/// holds the mutable borrow of its own state.
fn draw_failure(ui: &mut Ui, locale: Locale, d: &client::Diagnosis) {
    ui.add_space(4.0);
    ui.label(
        RichText::new(l10n::failure_headline(locale, d))
            .strong()
            .color(w::bad()),
    );
    ui.add(
        egui::Label::new(
            RichText::new(l10n::failure_next_action(locale, d))
                .small()
                .color(w::text()),
        )
        .wrap(),
    );
    let detail = l10n::fmt(locale, Key::DetailPrefix, &[&d.detail]);
    ui.add(egui::Label::new(RichText::new(detail).small().monospace().color(w::dim())).wrap());
}

/// The workload chip's close affordance, painted instead of typed: `U+2715`
/// has no glyph in the shipped faces, so the cross is two line segments drawn
/// with the painter — no font dependency, no tofu. It carries its own
/// AccessKit name (so a screen reader can announce it) and is operable from
/// the keyboard like any focused button. Returns true when activated.
fn workload_close(ui: &mut Ui, locale: Locale) -> bool {
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(14.0, 14.0), egui::Sense::click());
    let label = l10n::text(locale, Key::AccessClearWorkload);
    // `Role` (egui 0.37's renamed `WidgetType`) keeps this warning-free.
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, label));
    let hovered = resp.hovered() || resp.has_focus();
    let stroke = egui::Stroke::new(1.6, if hovered { w::text() } else { w::accent() });
    let cross = rect.shrink(3.5);
    let p = ui.painter_at(rect);
    p.line_segment([cross.left_top(), cross.right_bottom()], stroke);
    p.line_segment([cross.right_top(), cross.left_bottom()], stroke);
    let activated = resp.clicked()
        || (resp.has_focus()
            && ui.input(|i| i.key_pressed(egui::Key::Enter) || i.key_pressed(egui::Key::Space)));
    let _ = resp
        .on_hover_text(l10n::text(locale, Key::HoverClearWorkload))
        .on_hover_cursor(egui::CursorIcon::PointingHand);
    activated
}

/// The age chip's tooltip: the localized "time since a new sample" line, the
/// localized lag fragment when the agent sample time is known, the localized
/// sample diagnostics and the canonical English support summary. An absent lag
/// contributes nothing at all, so a Chinese tooltip never falls back to the
/// English `(lag N ms)` parenthetical.
fn age_tooltip(locale: Locale, lag_ms: Option<i64>, diag: &str) -> String {
    let lag = lag_ms
        .map(|l| l10n::fmt(locale, Key::Lag, &[&l.to_string()]))
        .unwrap_or_default();
    l10n::fmt(locale, Key::AgeHover, &[&lag, diag])
}

/// The visible note for a failed "Open logs": localized sentence, verbatim
/// handler name and OS error text.
fn open_logs_note(locale: Locale, e: store::OpenLogsError) -> String {
    match e {
        store::OpenLogsError::NoDataDir => l10n::text(locale, Key::LogsNoDataDir).to_string(),
        store::OpenLogsError::Spawn { cmd, error } => {
            l10n::fmt(locale, Key::LogsRunFailed, &[&cmd, &error])
        }
    }
}

impl App {
    pub fn new(ctx: egui::Context) -> Self {
        let cfg = store::load_config();
        // Per-source token from the OS credential store (or env override).
        let (token, token_src) = match cfg.active_source() {
            Some(s) => store::load_token_for(&s.name),
            None => (None, TokenSource::Missing),
        };
        // Lazy runtime: fresh installs (no sources) skip the thread spawn
        // at launch so the wizard opens instantly; the runtime is built
        // on demand by `ensure_rt` on the first Test/connect.
        let rt = if cfg.active_source().is_some() {
            Self::build_rt()
        } else {
            None
        };
        let mut app = Self::with(cfg, token, token_src, rt);
        // User themes live beside config.json; a broken file is reported in the
        // Theme pane and leaves the app on the default palette.
        app.reload_themes(store::themes_dir());
        style_with(&ctx, app.cfg.compact);
        // Install the bundled CJK faces before the first frame, so a Chinese
        // locale never paints a single frame of tofu at launch.
        let loc = app.cfg.locale();
        l10n::install_fonts(&ctx, loc);
        app.fonts_locale = Some(loc);
        app.settings_open = app.token.is_none() && app.onboard.is_none();
        app.start_client(&ctx);
        // Launch release check on its own thread; never blocks startup.
        // Skipped when a persisted check is still fresh (24 h cadence).
        // Store builds have no updater at all: the MSIX is sealed.
        #[cfg(not(feature = "store"))]
        {
            app.update_auto = true;
            if app.update.due() {
                app.start_update_check();
            }
        }
        app.update_title(&ctx);
        app
    }

    /// Construct without a runtime or client (tests).
    pub fn with(
        cfg: Config,
        token: Option<String>,
        token_src: TokenSource,
        rt: Option<tokio::runtime::Runtime>,
    ) -> Self {
        let first_run = cfg.sources.is_empty();
        // Seed before the move below: restores the 24 h cadence and any
        // skipped release across restarts. Store builds have no updater.
        #[cfg(not(feature = "store"))]
        let update = UpdateCheck::with_persisted(
            cfg.update_last_check_ms,
            cfg.update_skipped.clone(),
            client::now_ms(),
        );
        // Seed the thread's palette from the stored id before the first
        // frame: a known id wins, anything else is the default theme.
        let themes = crate::theme::builtin_themes();
        let idx = crate::theme::resolve(&themes, &cfg.theme);
        crate::theme::set_active(themes[idx].palette, themes[idx].light_base);
        Self {
            url_edit: cfg
                .active_source()
                .map(|s| s.url.clone())
                .unwrap_or_default(),
            cfg,
            shared: Arc::new(Mutex::new(State::default())),
            rt,
            task: None,
            token,
            token_src,
            proc_chrome: 0.0,
            group_scroll_max: 0.0,
            selected: None,
            pinned: None,
            detail_pid: Arc::new(AtomicU32::new(client::NO_DETAIL_PID)),
            spike_request: Arc::new(AtomicBool::new(false)),
            spikes_open: false,
            spikes_was_open: false,
            spike_selected: None,
            settings_open: false,
            settings_tab: SettingsTab::Connection,
            themes,
            theme_errors: Vec::new(),
            theme_msg: None,
            token_edit: String::new(),
            settings_msg: None,
            source_name_edit: String::new(),
            source_url_edit: String::new(),
            source_token_edit: String::new(),
            source_msg: None,
            source_probes: Probes::default(),
            source_failure: None,
            test_rx: None,
            testing: false,
            onboard: if first_run {
                Some(Onboard::default())
            } else {
                None
            },
            kill_confirm: None,
            kill_focused_for: None,
            settings_was_open: false,
            kill_tx: None,
            kill_note: None,
            pending_source: None,
            selection_generation: Arc::new(AtomicU64::new(0)),
            session_seq: Arc::new(AtomicU64::new(0)),
            agent_version_seen: None,
            agent_arch_seen: None,
            agent_boot_nonce_seen: None,
            agent_notice_watch: version::NoticeWatch::default(),
            #[cfg(not(feature = "store"))]
            agent_target: None,
            #[cfg(not(feature = "store"))]
            agent_upgrade: agent_upgrade::AgentUpgrade::default(),
            #[cfg(not(feature = "store"))]
            upgrade_rx: None,
            #[cfg(not(feature = "store"))]
            upgrade_reconnect: false,
            #[cfg(not(feature = "store"))]
            update,
            #[cfg(not(feature = "store"))]
            update_open: false,
            #[cfg(not(feature = "store"))]
            update_auto: false,
            pair_discovery: discovery::Discovery::default(),
            pair_new: None,
            pair_addr_edit: String::new(),
            pair_msg: None,
            font_notice_open: false,
            fonts_locale: None,
            splitter_dirty: false,
        }
    }

    #[cfg(test)]
    pub fn shared(&self) -> Arc<Mutex<State>> {
        self.shared.clone()
    }

    /// The active UI language (resolved from the persisted setting).
    fn loc(&self) -> Locale {
        self.cfg.locale()
    }

    /// Switch language: store the canonical id in the config, persist it
    /// through the existing atomic `save_config` path, and let the next frame
    /// reinstall the fonts. Nothing else about the window's state changes.
    fn set_language(&mut self, loc: Locale) {
        if self.cfg.locale() == loc {
            return;
        }
        self.cfg.language = loc.id().to_string();
        let _ = store::save_config(&self.cfg);
    }

    /// Switch the update channel (#132): store the canonical id like every
    /// other persisted setting. Nothing else changes — an already-fetched
    /// offer stays until the next check, the prompt-once state keys on
    /// version strings either way, and installing a migration stable never
    /// calls this: leaving Dev stays the user's explicit Settings choice.
    /// Compiled out of Store builds with the rest of the updater.
    #[cfg(not(feature = "store"))]
    fn set_update_channel(&mut self, channel: store::UpdateChannel) {
        if self.cfg.resolved_update_channel() == channel {
            return;
        }
        self.cfg.update_channel = channel.id().to_string();
        let _ = store::save_config(&self.cfg);
    }

    /// Start a release check on the configured channel (#132). Stable is
    /// the unchanged `/latest` check; Dev fetches the fixed version asset
    /// plus the newest stable tag for the migration rule. Every call site
    /// (launch auto-check, the 24 h due re-check, the Updates tab button,
    /// the dialog's recheck) goes through here so the channel is honoured
    /// everywhere. Compiled out of Store builds.
    #[cfg(not(feature = "store"))]
    fn start_update_check(&mut self) {
        match self.cfg.resolved_update_channel() {
            store::UpdateChannel::Stable => self.update.start(update::fetch_latest_release),
            store::UpdateChannel::Dev => self
                .update
                .start_dev(update::fetch_dev_version, update::fetch_latest_release),
        }
    }

    fn build_rt() -> Option<tokio::runtime::Runtime> {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .thread_name("ebbtop-client")
            .build()
            .ok()
    }

    /// Build the client runtime on first use (fresh installs skip it at
    /// launch; the first Test/connect pays it instead).
    fn ensure_rt(&mut self) {
        if self.rt.is_none() {
            self.rt = Self::build_rt();
        }
    }

    /// Point every mirrored observation and the push state at the host that is
    /// selected now.
    ///
    /// C2: the mirrored version/arch/nonce, the catch-up watch and the push
    /// state all describe one host. They are cleared and re-bound whenever a
    /// session starts, so the Settings frame after a picker switch can never
    /// render host A's version/arch while B is selected, and no push can be
    /// planned for B from A's data.
    fn bind_observations(&mut self) {
        self.agent_version_seen = None;
        self.agent_arch_seen = None;
        self.agent_boot_nonce_seen = None;
        self.agent_notice_watch = version::NoticeWatch::default();
        #[cfg(not(feature = "store"))]
        {
            let selected = self
                .cfg
                .active_source()
                .map(|s| (s.name.clone(), s.url.clone()));
            match selected {
                Some((name, url)) => self.agent_upgrade.select(
                    agent_upgrade::SourceId::new(&name, &url),
                    self.selection_generation.load(Ordering::SeqCst),
                ),
                None => self.agent_upgrade.deselect(),
            }
        }
    }

    fn start_client(&mut self, ctx: &egui::Context) {
        self.bind_observations();
        if let Some(t) = self.task.take() {
            t.abort();
        }
        // Every session gets its own sequence number. An in-flight event from
        // the previous session is dropped instead of being applied to the new
        // host's shared state, so a late metrics frame cannot cross a switch.
        let session = self.session_seq.fetch_add(1, Ordering::SeqCst) + 1;
        // The selection generation this session is bound to. `start_client`
        // runs after `use_active_source` bumped it, so the pair identifies the
        // host observations belong to.
        let sink = SessionSink {
            shared: self.shared.clone(),
            session_seq: self.session_seq.clone(),
            selection_generation: self.selection_generation.clone(),
            tag: SessionTag {
                session,
                generation: self.selection_generation.load(Ordering::SeqCst),
            },
        };
        let mut st = self.shared.lock().unwrap_or_else(|e| e.into_inner());
        *st = State::default();
        // Seed the session's scope from the stored one: the pane explains a
        // read-only source on the very first frame, before any reply.
        st.scope_read_only = self
            .cfg
            .active_source()
            .is_some_and(|s| s.scope.is_read_only());
        drop(st);
        self.kill_tx = None;
        // A request belongs to the previous host: clear the one-shot flag and
        // the identity selection. An open panel will ask the new host on its
        // next frame because the fresh State starts at `ObservationsStatus::Idle`.
        self.spike_request.store(false, Ordering::Relaxed);
        self.spike_selected = None;
        if self.cfg.active_source().is_some() {
            self.ensure_rt();
        }
        let Some(rt) = &self.rt else { return };
        // No sources yet (fresh install): leave the status at CONNECTING
        // until onboarding adds the first source.
        let Some(url) = self.cfg.active_source().map(|s| s.url.clone()) else {
            return;
        };
        let mut cc = ClientConfig::new(url, self.token.clone());
        // A paired read-only credential is known before the first tick: the
        // session sends no detail request and no kill, and the pane explains
        // why instead of looking like a dead selector.
        cc.scope = self
            .cfg
            .active_source()
            .map(|s| s.scope)
            .unwrap_or_default();
        // Same atomic the GUI mirrors `selected` into; a reconnect reuses it.
        cc.detail_pid = self.detail_pid.clone();
        cc.observations_requested = self.spike_request.clone();
        let shared = self.shared.clone();
        let ctx = ctx.clone();
        let log_shared = shared.clone();
        // Phase 2 kill: queued on the client's connection, between ticks.
        let (kill_tx, kill_rx) = mpsc::unbounded_channel::<KillJob>();
        self.kill_tx = Some(kill_tx);
        self.task = Some(rt.spawn(async move {
            // Evidence for the overnight check: one stats line a minute.
            let logger = tokio::spawn(async move {
                let mut t = tokio::time::interval(Duration::from_secs(60));
                t.tick().await;
                loop {
                    t.tick().await;
                    let line = log_shared
                        .lock()
                        .map(|s| s.summary_line(client::now_ms()))
                        .unwrap_or_default();
                    store::append_log(&line);
                }
            });
            struct AbortOnDrop(tokio::task::JoinHandle<()>);
            impl Drop for AbortOnDrop {
                fn drop(&mut self) {
                    self.0.abort();
                }
            }
            let _guard = AbortOnDrop(logger);
            store::append_log(&format!("start url={}", cc.url));
            client::run_with_kill(cc, Some(kill_rx), move |ev| {
                // A replaced session (or a switch to a new selection
                // generation) stops applying here: its frames belong to the
                // host that was selected when it started.
                if !sink.is_current() {
                    return;
                }
                if let client::Event::Disconnected { reason, retry_in } = &ev {
                    store::append_log(&format!(
                        "disconnected reason={reason} retry_ms={}",
                        retry_in.as_millis()
                    ));
                }
                if let client::Event::KillResult { r, .. } = &ev {
                    store::append_log(&format!(
                        "kill pid={} signal={} ok={}",
                        r.pid, r.signal, r.ok
                    ));
                }
                // The generation is re-checked under the lock: this is the
                // callback boundary the C2 race crossed.
                sink.publish(ev, client::now_ms());
                ctx.request_repaint();
            })
            .await
        }));
    }

    /// The version every host is compared against: the newest release tag the
    /// updater fetched this session (`CheckOutcome::Available`/`UpToDate`),
    /// else this build.
    ///
    /// The fallback is this build's version on purpose. Before the first check
    /// of a session the client knows no other target, and a Store build has no
    /// updater at all, so its target is its own version — exactly the behaviour
    /// before 0.5.1.
    fn agent_target(&self) -> String {
        #[cfg(not(feature = "store"))]
        if let Some(target) = &self.agent_target {
            return target.clone();
        }
        version::current_version().to_string()
    }

    /// Mirror the updater's status into the target. Called every frame; the
    /// target only changes when a check lands, and a later failed check leaves
    /// the last known target in place rather than dropping back to this build.
    #[cfg(not(feature = "store"))]
    fn absorb_update_status(&mut self) {
        let status = self.update.status().clone();
        if let UpdateStatus::Available { version, .. } | UpdateStatus::UpToDate { version } = status
            && let Some(label) = version::agent_version_label(Some(&version))
        {
            self.agent_target = Some(label);
        }
    }

    /// Drain the pushed-upgrade worker and watch a host that accepted one.
    ///
    /// Runs before the frame's shared state is drawn, so every state change is
    /// reflected in the same frame; it only reads the mirrored metrics fields,
    /// never the lock the caller holds. Every reply is checked against the
    /// selection that admitted it (C2): a reply for a host the operator has
    /// left is never applied to the host selected now, and a refusal stays
    /// attached to the host that sent it.
    #[cfg(not(feature = "store"))]
    fn poll_agent_upgrade(&mut self) {
        let agent = self.agent_version_seen.clone();
        let nonce = self.agent_boot_nonce_seen.clone();
        if self
            .agent_upgrade
            .observe(agent.as_deref(), nonce.as_deref(), client::now_ms())
        {
            self.log_agent_upgrade();
        }
        let msg = match self.upgrade_rx.as_ref() {
            Some((_, rx)) => match rx.try_recv() {
                Ok(m) => Some(m),
                Err(std::sync::mpsc::TryRecvError::Empty) => None,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    Some(Err("agent upgrade thread ended".to_string()))
                }
            },
            None => None,
        };
        let Some(msg) = msg else { return };
        let Some((selection, _)) = self.upgrade_rx.take() else {
            return;
        };
        let current = self.agent_upgrade.selection() == Some(&selection);
        match msg {
            Ok(reply) if current => {
                let accepted = reply == agent_upgrade::Reply::Accepted;
                self.agent_upgrade.replied(reply, client::now_ms());
                if accepted {
                    // The agent stops its own service once the unit runs: drop
                    // the session on purpose and let the existing backoff bring
                    // it back when the new agent is up.
                    self.upgrade_reconnect = true;
                }
                self.log_agent_upgrade();
            }
            Ok(agent_upgrade::Reply::Unsupported { reason }) => {
                // The operator moved to another host while this push was in
                // flight. The refusal is a fact about the (host, generation)
                // that answered, so it is kept for exactly that selection and
                // never suppresses another host or a later epoch of this one.
                store::append_log(&format!(
                    "agent upgrade refusal kept for {}: {reason}",
                    selection.source.name()
                ));
                self.agent_upgrade.record_refusal(selection, reason);
            }
            Ok(_) => store::append_log(&format!(
                "agent upgrade reply from {} ignored after a source switch",
                selection.source.name()
            )),
            Err(e) => {
                if current {
                    // Transport, the release sums/hash check, or the worker.
                    self.agent_upgrade.fail(e);
                    self.log_agent_upgrade();
                } else {
                    store::append_log(&format!(
                        "agent upgrade failure from {} ignored after a source switch: {e}",
                        selection.source.name()
                    ));
                }
            }
        }
    }

    /// One canonical English log line per state transition (log lines are
    /// never localized; the panes localize what they draw).
    #[cfg(not(feature = "store"))]
    fn log_agent_upgrade(&self) {
        use agent_upgrade::Phase;
        match self.agent_upgrade.phase() {
            Phase::Idle | Phase::InFlight { .. } => {}
            Phase::Upgrading { from, target, .. } => store::append_log(&format!(
                "agent upgrade accepted from={from} target={target}"
            )),
            Phase::Confirmed { from, to } => {
                store::append_log(&format!("agent upgrade confirmed {from} -> {to}"))
            }
            Phase::RestartedOnPrevious { from, target } => store::append_log(&format!(
                "agent upgrade restarted on previous version from={from} target={target}"
            )),
            Phase::Unsupported { reason } => {
                store::append_log(&format!("agent upgrade unsupported: {reason}"))
            }
            Phase::Failed { reason } => {
                store::append_log(&format!("agent upgrade failed: {reason}"))
            }
        }
    }

    /// The operator clicked Send: decide, then download-and-post on a worker
    /// thread. Nothing is sent when the plan refuses, and nothing is sent twice
    /// for a host that already answered `unsupported`.
    ///
    /// The plan is built from the mirrored metrics of the *selected* host and
    /// the attempt is admitted under that host's selection (C2), so a switch
    /// cannot dispatch to B on A's version/arch: `bind_observations` has
    /// already cleared A's mirrored values, and the plan refuses for a host
    /// that reports nothing.
    #[cfg(not(feature = "store"))]
    fn begin_agent_upgrade(&mut self) {
        let Some((name, source_url)) = self
            .cfg
            .active_source()
            .map(|s| (s.name.clone(), s.url.clone()))
        else {
            self.agent_upgrade.fail("no source configured");
            return;
        };
        let selection = agent_upgrade::Selection {
            source: agent_upgrade::SourceId::new(&name, &source_url),
            generation: self.selection_generation.load(Ordering::SeqCst),
        };
        if self.agent_upgrade.selection() != Some(&selection) {
            self.agent_upgrade
                .select(selection.source.clone(), selection.generation);
        }
        let target = self.agent_target();
        let agent = self.agent_version_seen.clone();
        let arch = self.agent_arch_seen.clone();
        let asset = match agent_upgrade::plan(agent.as_deref(), &target, arch.as_deref()) {
            agent_upgrade::Plan::Push { asset } => asset,
            agent_upgrade::Plan::Notice { reason } => {
                store::append_log(&format!("agent upgrade not attempted: {reason}"));
                return;
            }
        };
        let Some(token) = self.token.clone().filter(|t| !t.is_empty()) else {
            self.agent_upgrade.fail("no stored credential");
            return;
        };
        // The labelled build, for the log line and the "confirmed" text.
        let from = version::agent_version_label(agent.as_deref())
            .unwrap_or_else(|| agent.clone().unwrap_or_default());
        // The restart baseline is the nonce observed for this host now, at
        // admission, not one read when the reply lands.
        if !self
            .agent_upgrade
            .begin(&from, &target, self.agent_boot_nonce_seen.as_deref())
        {
            return;
        }
        let (tx, rx) = std::sync::mpsc::channel();
        match agent_upgrade::start(source_url, token, target.clone(), asset, tx) {
            Ok(()) => {
                self.upgrade_rx = Some((selection, rx));
                store::append_log(&format!(
                    "agent upgrade started from={from} target={target} asset={asset}"
                ));
            }
            Err(e) => {
                self.agent_upgrade.fail(e.clone());
                store::append_log(&format!("agent upgrade failed to start: {e}"));
            }
        }
    }

    /// The pushed-upgrade controls under the notice: the one button, the plan's
    /// refusal when there is none, and the state the host is in. Desktop builds
    /// only — the Store package has no downloader, so it keeps the notice.
    #[cfg(not(feature = "store"))]
    fn agent_upgrade_controls(&mut self, ui: &mut Ui) {
        let loc = self.loc();
        let target = self.agent_target();
        let agent = self.agent_version_seen.clone();
        let arch = self.agent_arch_seen.clone();
        let plan = agent_upgrade::plan(agent.as_deref(), &target, arch.as_deref());
        ui.horizontal_wrapped(|ui| {
            match &plan {
                agent_upgrade::Plan::Push { .. } => {
                    let can = self.agent_upgrade.can_push() && self.token.is_some();
                    if ui
                        .add_enabled(can, egui::Button::new(l10n::text(loc, Key::BtnSendPackage)))
                        .clicked()
                    {
                        self.begin_agent_upgrade();
                    }
                }
                agent_upgrade::Plan::Notice { reason } => {
                    ui.label(
                        RichText::new(l10n::fmt(loc, Key::UpgradeNotPossible, &[reason]))
                            .small()
                            .color(w::dim()),
                    );
                }
            }
            if let Some((text, color)) = self.agent_upgrade_state_text(loc) {
                ui.label(RichText::new(text).small().color(color));
            }
        });
    }

    /// The five states, as one line and its colour. `None` while idle: the
    /// notice alone is the surface until an operator does something.
    #[cfg(not(feature = "store"))]
    fn agent_upgrade_state_text(&self, loc: Locale) -> Option<(String, egui::Color32)> {
        use agent_upgrade::Phase;
        match self.agent_upgrade.phase() {
            Phase::Idle => None,
            Phase::InFlight { .. } => {
                Some((l10n::text(loc, Key::UpgradeInFlight).to_string(), w::dim()))
            }
            Phase::Upgrading { .. } => {
                Some((l10n::text(loc, Key::UpgradeRunning).to_string(), w::warn()))
            }
            Phase::Confirmed { from, to } => {
                Some((l10n::fmt(loc, Key::UpgradeConfirmed, &[from, to]), w::ok()))
            }
            // A restart that kept the previous version: the installer's own
            // account is in the upgrade unit's journal, never on the wire.
            Phase::RestartedOnPrevious { .. } => Some((
                l10n::fmt(
                    loc,
                    Key::UpgradeRestartedOnPrevious,
                    &[version::INSTALLER_JOURNAL_COMMAND],
                ),
                w::bad(),
            )),
            Phase::Unsupported { reason } => Some((
                l10n::fmt(loc, Key::UpgradeUnsupported, &[reason]),
                w::warn(),
            )),
            Phase::Failed { reason } => {
                Some((l10n::fmt(loc, Key::UpgradeFailed, &[reason]), w::bad()))
            }
        }
    }

    pub fn draw(&mut self, ui: &mut Ui) {
        // Fonts follow the language setting: install on the first frame (a
        // test-built app has no `App::new`) and again after a locale switch.
        // Widget ids are positional, so this rebuilds the glyph atlas only.
        let loc = self.loc();
        crate::l10n::Locale::set_active(loc);
        // Tag every AccessKit node with the UI language (A-11): egui's
        // adapter never sets it, so this output-hook post-pass does.
        // Registering every frame is safe — egui ignores a plugin whose
        // type is already present — and it covers contexts that never saw
        // `App::new` (the headless tests), like the font install below.
        ui.ctx().add_plugin(l10n::AccessKitLanguagePlugin);
        if self.fonts_locale != Some(loc) {
            l10n::install_fonts(ui.ctx(), loc);
            self.fonts_locale = Some(loc);
        }
        // The Settings chord (`⌘,` / `Ctrl+,`), consumed before any pane draws
        // so the keystroke never reaches the focused text field as a
        // character. A modified chord does not conflict with text editing
        // (`conflicts_with_text_editing()` is false for it), so there is no
        // focus guard: `egui_wants_keyboard_input()` is true for any focused
        // widget, not only text fields, and gating on it would switch the
        // shortcut off for keyboard-only users. Already-open is a no-op: the
        // window holds unsaved edits (`url_edit`, `token_edit`, the add-source
        // fields), and an accidental second press must not discard them. The
        // key is consumed either way, so it cannot fall through to a field.
        if ui.input_mut(|i| i.consume_shortcut(&OPEN_SETTINGS)) && !self.settings_open {
            self.open_settings();
        }
        // Release check bookkeeping: drain a finished check (logging the
        // outcome), re-check at the interval, and pop the dialog for a
        // version the user has not seen yet. The fetch runs on its own
        // thread; none of this blocks the frame. Store builds compile the
        // whole block out (sealed MSIX, Store-delivered updates).
        #[cfg(not(feature = "store"))]
        {
            if self.update.poll() {
                // Persist the check time only when a *check* finished (the
                // three arms below). poll() also fires for download-progress
                // transitions, and rewriting config.json at frame rate for
                // the length of a download was needless IO churn.
                let mut check_finished = false;
                match self.update.status() {
                    UpdateStatus::Available { version, .. } => {
                        store::append_log(&format!(
                            "update available {version} (current {})",
                            version::current_version()
                        ));
                        check_finished = true;
                    }
                    UpdateStatus::UpToDate { version } => {
                        store::append_log(&format!("update check up to date {version}"));
                        check_finished = true;
                    }
                    UpdateStatus::Failed(e) => {
                        store::append_log(&format!("update check failed: {e}"));
                        check_finished = true;
                    }
                    _ => {}
                }
                if check_finished {
                    self.cfg.update_last_check_ms = client::now_ms();
                    let _ = store::save_config(&self.cfg);
                }
            }
            if self.update_auto && self.update.due() {
                self.start_update_check();
            }
            if self.update.should_prompt() {
                self.update_open = true;
                self.update.mark_notified();
            }
            // The newest tag the updater fetched is the target every host is
            // compared against (Slice A). Kept after a later failed check: a
            // transient network failure must not drop the target back to this
            // build.
            self.absorb_update_status();
            self.poll_agent_upgrade();
        }
        let now = client::now_ms();
        let shared = self.shared.clone();
        let mut st = shared.lock().unwrap_or_else(|e| e.into_inner());
        ui.ctx().request_repaint_after(Duration::from_millis(250));
        // Issue 17: the configured host's agent version is already on the
        // wire. Mirror it for Settings and decide on the dismissible notice.
        // Safeguard #2: when the host reports nothing live (absent or
        // blank), the last readable version remembered for the active
        // source is effective instead, so a host DOWN from version skew
        // after a client update/restart still raises the notice. A
        // malformed live report still wins (see `effective_agent_version`).
        let agent_ver = st.metrics.as_ref().and_then(|m| m.agent_version.clone());
        let persisted_ver = self
            .cfg
            .active_source()
            .and_then(|s| s.last_agent_version.clone());
        let effective =
            version::effective_agent_version(agent_ver.as_deref(), persisted_ver.as_deref());
        self.agent_version_seen = effective.map(|v| v.to_string());
        // Remember a readable live version for this source. This block runs
        // per frame, so the config is written (and the line logged) only on
        // the frame the remembered value actually changes — never per frame.
        // The line carries the source name and the version label only,
        // scrubbed of the token; never a URL.
        let remembered = version::remember_agent_version(&persisted_ver, agent_ver.as_deref());
        if remembered != persisted_ver && self.cfg.sources.get(self.cfg.active).is_some() {
            let source_name = self.cfg.sources[self.cfg.active].name.clone();
            self.cfg.sources[self.cfg.active].last_agent_version = remembered.clone();
            let _ = store::save_config(&self.cfg);
            if let Some(label) = remembered
                .as_deref()
                .and_then(|v| version::agent_version_label(Some(v)))
            {
                store::append_log(&store::scrub_secret(
                    &format!("agent version remembered source={source_name} version={label}"),
                    self.token.as_deref(),
                ));
            }
        }
        // 0.5.1: the push needs the host's architecture and, to tell a restart
        // from a slow upgrade, its per-boot nonce. Both are additive fields a
        // legacy agent simply does not report.
        self.agent_arch_seen = st.metrics.as_ref().and_then(|m| m.arch.clone());
        self.agent_boot_nonce_seen = st.metrics.as_ref().and_then(|m| m.boot_nonce.clone());
        // Close the notice's loop: one log line on the frame a host that was
        // behind reaches the release target.
        let agent_now = self.agent_version_seen.clone();
        let target_now = self.agent_target();
        if let Some(line) = self
            .agent_notice_watch
            .observe(agent_now.as_deref(), &target_now)
        {
            store::append_log(&line);
        }

        // The window's top bar: its own lifted palette fill, a wordmark at
        // the leading edge, and a full-width rule on the bottom edge.
        // `show_separator_line(false)`: the bar supplies its own palette rule
        // instead of egui's neutral panel line, so the band below is exactly
        // the bar's height (36 px; the old strip plus its line was 33 px).
        let bar = egui::Panel::top("status")
            .show_separator_line(false)
            .frame(
                egui::Frame::new()
                    .fill(w::bar())
                    .inner_margin(egui::Margin::symmetric(10, 8)),
            )
            .show(ui, |ui| self.status_bar(ui, &mut st, now));
        // One flat pixel of the palette's blue along the bar's whole bottom
        // edge. Painted on the bar's last row, so it costs the layout nothing
        // and spans the window width, not just the content area.
        let bar_rect = bar.response.rect;
        ui.painter().rect_filled(
            egui::Rect::from_min_size(
                egui::pos2(0.0, bar_rect.bottom() - w::BAR_RULE),
                egui::vec2(ui.ctx().content_rect().width(), w::BAR_RULE),
            ),
            0.0,
            w::bar_rule_color(),
        );

        egui::CentralPanel::default_margins()
            .frame(egui::Frame::new().fill(w::bg()).inner_margin(8.0))
            .show(ui, |ui| {
                let slots = self.cfg.window_s as usize;
                let wide = ui.available_width() >= 1100.0;
                let total_h = ui.available_height();
                // The resource zone renders only resource-zone kinds; an empty
                // resource zone still draws the Add control, which is the one
                // way back to a module the operator removed.
                let any_top = self.cfg.module_list().iter().any(|m| {
                    m.kind.zone() == store::ModuleZone::Resource
                        && m.kind != store::ModuleKind::Unknown
                });
                if any_top {
                    let frac = self.cfg.top_frac.clamp(0.25, 0.75);
                    // Dynamic handoff: if every process-table instance is
                    // collapsed, give the freed height to the top boxes instead
                    // of leaving it blank at the bottom. One bool branch.
                    let proc_collapsed = self
                        .cfg
                        .module_list()
                        .iter()
                        .filter(|m| m.kind == store::ModuleKind::ProcessTable)
                        .all(|m| m.collapsed);
                    let top_max = if proc_collapsed {
                        total_h.max(120.0)
                    } else if total_h > 0.0 {
                        (total_h * frac).max(120.0)
                    } else {
                        120.0
                    };
                    egui::ScrollArea::vertical()
                        .id_salt("top")
                        .max_height(top_max)
                        .auto_shrink([false, true])
                        .show(ui, |ui| self.module_zone(ui, &st, slots, wide));
                    // Drag handle (phase 2): adjust the saved ratio.
                    // One 8px allocate + paint per frame — no per-frame alloc.
                    let (rect, resp) = ui.allocate_exact_size(
                        egui::vec2(ui.available_width(), 8.0),
                        egui::Sense::drag(),
                    );
                    let hover_like = resp.hovered() || resp.dragged() || resp.has_focus();
                    let line_col = if hover_like { w::accent() } else { w::line() };
                    let cy = rect.center().y;
                    ui.painter_at(rect).line_segment(
                        [
                            egui::pos2(rect.left() + 4.0, cy),
                            egui::pos2(rect.right() - 4.0, cy),
                        ],
                        egui::Stroke::new(if hover_like { 2.0 } else { 1.0 }, line_col),
                    );
                    let resp = resp.on_hover_cursor(egui::CursorIcon::ResizeVertical);
                    // Name the handle for assistive tech (A-2): the
                    // splitter role plus the same label the Settings
                    // slider uses for the value it adjusts.
                    resp.ctx.accesskit_node_builder(resp.id, |node| {
                        node.set_role(egui::accesskit::Role::Splitter);
                        node.set_language(loc.id());
                        node.set_label(l10n::text(loc, Key::TopHeight));
                        node.set_bounds(egui::accesskit::Rect {
                            x0: resp.rect.min.x.into(),
                            y0: resp.rect.min.y.into(),
                            x1: resp.rect.max.x.into(),
                            y1: resp.rect.max.y.into(),
                        });
                    });
                    if resp.dragged() {
                        let d = resp.drag_delta().y;
                        if d.abs() > 0.0 && total_h > 0.0 {
                            let nf = (self.cfg.top_frac + d / total_h).clamp(0.25, 0.75);
                            if nf != self.cfg.top_frac {
                                self.cfg.top_frac = nf;
                                self.splitter_dirty = true;
                            }
                        }
                    }
                    // Keyboard operation (A-8): arrows move the ratio in
                    // 2pt steps, Page keys in 10pt steps; same clamp as
                    // the drag, saved per press. The focus lock filter
                    // (the slider pattern) keeps arrow-key focus
                    // navigation from stranding the ratio mid-adjust.
                    if resp.has_focus() {
                        resp.ctx.memory_mut(|m| {
                            m.set_focus_lock_filter(
                                resp.id,
                                egui::EventFilter {
                                    vertical_arrows: true,
                                    ..Default::default()
                                },
                            );
                        });
                        // Consume the keys we act on: egui's arrow-key
                        // focus navigation would otherwise move focus
                        // away on the same press and strand the ratio.
                        let delta = ui.input_mut(|i| {
                            if i.consume_key(egui::Modifiers::NONE, egui::Key::PageDown) {
                                Some(0.10)
                            } else if i.consume_key(egui::Modifiers::NONE, egui::Key::ArrowDown) {
                                Some(0.02)
                            } else if i.consume_key(egui::Modifiers::NONE, egui::Key::PageUp) {
                                Some(-0.10)
                            } else if i.consume_key(egui::Modifiers::NONE, egui::Key::ArrowUp) {
                                Some(-0.02)
                            } else {
                                None
                            }
                        });
                        if let Some(delta) = delta {
                            let nf = (self.cfg.top_frac + delta).clamp(0.25, 0.75);
                            if nf != self.cfg.top_frac {
                                self.cfg.top_frac = nf;
                                let _ = store::save_config(&self.cfg);
                            }
                        }
                    }
                    // One config write per drag, on release with the final
                    // fraction — not one serialize + rename per drag frame.
                    if resp.drag_stopped() && self.splitter_dirty {
                        self.splitter_dirty = false;
                        let _ = store::save_config(&self.cfg);
                    }
                } else {
                    // No resource modules: the Add control is the only way back
                    // to a resource module the operator removed. One 24 pt row,
                    // so the process zone below still shows its first rows at
                    // 480x420.
                    self.add_module_row(ui);
                }
                // The process zone follows the same ordered list: its modules
                // (detail inspector, workload roll-up, process table) draw in
                // list order below the resource zone.
                self.process_zone(ui, &st, slots);
            });
        // On-demand spike observations for the selected host. Drawn with the
        // frame's state lock held, like the other windows; it never takes the
        // lock itself.
        self.spike_observations(ui.ctx(), &mut st);
        drop(st);
        // A pushed upgrade was accepted: the agent is about to stop its own
        // service, so the session is dropped on purpose here and reopened with
        // the client's existing backoff (0.5 s doubling to 4 s) until the new
        // agent answers. Deferred to here because the reconnect resets the
        // shared state, which this frame held locked.
        #[cfg(not(feature = "store"))]
        if self.upgrade_reconnect {
            self.upgrade_reconnect = false;
            store::append_log("agent upgrade accepted; reconnecting");
            self.start_client(ui.ctx());
        }
        // Apply a status-bar picker choice now that the lock is released.
        if let Some(i) = self.pending_source.take() {
            self.cfg.active = i;
            let _ = store::save_config(&self.cfg);
            self.use_active_source(ui.ctx());
            store::append_log(&format!("picker switched active={i}"));
        }
        // Mirror the final selection for the client task's 1 s poll. The
        // proc_box update above is what changed it (click / Up / Down).
        // Store only on change: an atomic is cheap, but this runs every
        // 250 ms repaint. A selection change also retires a stale kill
        // notice: the reply belonged to the previously selected pid.
        let want = self.selected.unwrap_or(client::NO_DETAIL_PID);
        if self.detail_pid.load(Ordering::Relaxed) != want {
            self.detail_pid.store(want, Ordering::Relaxed);
            if let Ok(mut st) = self.shared.lock() {
                st.clear_kill();
            }
        }

        if self.settings_open {
            self.settings(ui.ctx());
        } else {
            // Cleared while closed so the next open is an "entering" frame and
            // takes focus again (the window may be closed by its own button,
            // which never reaches settings()).
            self.settings_was_open = false;
        }
        #[cfg(not(feature = "store"))]
        if self.update_open {
            self.update_dialog(ui.ctx());
        }
        if self.onboard.is_some() {
            self.onboarding(ui.ctx());
        }
        self.kill_dialog(ui.ctx());
        // The font license notice is independent of Settings: once opened it
        // stays readable while the rest of the window is used.
        self.font_notice(ui.ctx());
    }

    /// Phase 2 kill confirm dialog. Names the process and pid; the signal
    /// is chosen here (TERM default path, INT alternative). Sends exactly
    /// one job on the client's kill channel.
    fn kill_dialog(&mut self, ctx: &egui::Context) {
        let Some(kc) = self.kill_confirm.clone() else {
            return;
        };
        let loc = self.loc();
        let mut open = true;
        let mut sig: Option<KillSignal> = None;
        let mut cancel = false;
        let host = self
            .cfg
            .active_source()
            .map(|s| s.name.clone())
            .unwrap_or_else(|| l10n::text(loc, Key::HostFallback).to_string());
        // Fixed id: the title is localized, and window identity must not depend
        // on the locale (position and open state survive a language switch).
        egui::Window::new(l10n::text(loc, Key::KillTitle))
            .id(egui::Id::unique("kill-dialog"))
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                // A bounded width keeps the sentence inside the dialog at the
                // minimum window size, so no Chinese run is clipped out of view.
                ui.set_max_width(420.0);
                // The process name and pid are raw data: painted verbatim.
                ui.add(
                    egui::Label::new(RichText::new(l10n::fmt(
                        loc,
                        Key::KillConfirmBody,
                        &[&kc.name, &kc.pid.to_string(), &host],
                    )))
                    .wrap(),
                );
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    let term = ui.button(l10n::text(loc, Key::BtnSendTerm));
                    // A-3 / WCAG 2.4.3: egui windows are not modal and focus is
                    // not moved into them, so this confirm used to sit behind
                    // every visible table row in the tab order. Focus its
                    // default action once, on the frame the dialog appears, so
                    // the confirm is one keypress from opening instead of 84.
                    // Later frames leave focus alone: the user must be able to
                    // Tab on to Send INT or Cancel without being pulled back.
                    if self.kill_focused_for != Some(kc.pid) {
                        term.request_focus();
                        self.kill_focused_for = Some(kc.pid);
                    }
                    if term.clicked() {
                        sig = Some(KillSignal::Term);
                    }
                    if ui.button(l10n::text(loc, Key::BtnSendInt)).clicked() {
                        sig = Some(KillSignal::Int);
                    }
                    if ui.button(l10n::text(loc, Key::BtnCancel)).clicked() {
                        cancel = true;
                    }
                });
            });
        if let Some(s) = sig {
            self.queue_kill(&kc, s);
        } else if !open || cancel {
            self.kill_confirm = None;
        }
        // Clearing the marker when the dialog closes lets the same pid be
        // confirmed again later (the row can be killed once, but a refused or
        // cancelled confirm must still focus on a later reopen).
        if self.kill_confirm.is_none() {
            self.kill_focused_for = None;
        }
    }

    fn queue_kill(&mut self, kc: &KillConfirm, signal: KillSignal) {
        let loc = self.loc();
        // A read-only session never puts `kill:` on the wire (the client
        // session refuses to send it), so say why instead of queueing a
        // request whose refusal the user would read as a failure.
        let read_only = self
            .shared
            .lock()
            .map(|st| st.scope_read_only)
            .unwrap_or(false);
        if read_only {
            self.kill_note = Some(l10n::text(loc, Key::KillReadOnly).to_string());
            self.kill_confirm = None;
            return;
        }
        // A new attempt supersedes any previous reply (success or refusal).
        if let Ok(mut st) = self.shared.lock() {
            st.clear_kill();
        }
        if let Some(tx) = &self.kill_tx {
            let _ = tx.send(KillJob {
                pid: kc.pid,
                start_time_ms: kc.start_time_ms,
                signal,
            });
            // The pid and the signal name are data: never translated.
            self.kill_note = Some(l10n::fmt(
                loc,
                Key::KillSent,
                &[&kc.pid.to_string(), signal.as_str()],
            ));
        } else {
            self.kill_note = Some(l10n::text(loc, Key::KillUnavailable).to_string());
        }
        self.kill_confirm = None;
    }

    /// The resource zone: every module in the persisted list.
    ///
    /// `stacked` draws one column at every width. `paired` draws the two stored
    /// columns at wide widths; below the wide threshold it keeps the packing the
    /// previous build used — the graph-bearing panels (CPU, GPU) span the frame
    /// and the remaining modules alternate between two lanes, which is exactly
    /// how the default set was arranged (memory and disk left, network right).
    /// That rule is derived, not copied: one column below 1100 px was measured
    /// to push the default list's network peak and disk graphs under the zone's
    /// height cap at 960x1000, i.e. it hid panels the previous build showed.
    /// The Add control always comes last, which keeps a module-less dashboard
    /// recoverable.
    fn module_zone(&mut self, ui: &mut Ui, st: &State, slots: usize, wide: bool) {
        // Only resource-zone kinds draw in this zone; process-zone kinds draw
        // below it from the same ordered list (see `process_zone`).
        let modules: Vec<store::ModuleEntry> = self
            .cfg
            .module_list()
            .into_iter()
            .filter(|m| m.kind.zone() == store::ModuleZone::Resource)
            .collect();
        let paired = self.cfg.resolved_module_layout() == store::ModuleLayout::Paired;
        // Wide frames keep the tall CPU graph; a narrow one keeps the
        // half-screen height it always used.
        let graph_h = if wide { 170.0 } else { 50.0 };
        // A GPU module has no panel at all when the host reports no GPU, so the
        // zone must not spend spacing on it (today's behaviour).
        let draws = |m: &store::ModuleEntry| m.kind != store::ModuleKind::Gpu || has_gpu(st);
        let graph_kind = |m: &store::ModuleEntry| {
            matches!(m.kind, store::ModuleKind::Cpu | store::ModuleKind::Gpu)
        };
        // At most one header action can fire per frame (a menu closes on use),
        // so the zone applies it once, after the draw, against the live list.
        let mut action: Option<(u64, w::ModuleAction)> = None;
        if !paired {
            let mut first = true;
            for m in modules.iter().filter(|m| draws(m)) {
                if !first {
                    ui.add_space(6.0);
                }
                first = false;
                if let Some(a) = self.module_box(ui, st, slots, graph_h, m) {
                    action = Some((m.id, a));
                }
            }
        } else if wide {
            ui.columns(2, |c| {
                for (col, cui) in c.iter_mut().enumerate() {
                    let mut first = true;
                    for m in modules
                        .iter()
                        .filter(|m| m.column as usize == col && draws(m))
                    {
                        if !first {
                            cui.add_space(6.0);
                        }
                        first = false;
                        if let Some(a) = self.module_box(cui, st, slots, graph_h, m) {
                            action = Some((m.id, a));
                        }
                    }
                }
            });
        } else {
            // Narrow paired: graph panels full width, then two lanes.
            let mut first = true;
            for m in modules.iter().filter(|m| graph_kind(m) && draws(m)) {
                if !first {
                    ui.add_space(6.0);
                }
                first = false;
                if let Some(a) = self.module_box(ui, st, slots, graph_h, m) {
                    action = Some((m.id, a));
                }
            }
            let compact: Vec<&store::ModuleEntry> =
                modules.iter().filter(|m| !graph_kind(m)).collect();
            if !compact.is_empty() {
                if !first {
                    ui.add_space(6.0);
                }
                ui.columns(2, |c| {
                    let mut filled = [false; 2];
                    for (i, m) in compact.iter().enumerate() {
                        let lane = i % 2;
                        if filled[lane] {
                            c[lane].add_space(6.0);
                        }
                        filled[lane] = true;
                        if let Some(a) = self.module_box(&mut c[lane], st, slots, graph_h, m) {
                            action = Some((m.id, a));
                        }
                    }
                });
            }
        }
        if let Some((id, a)) = action {
            self.apply_module_action(id, a, wide && paired);
        }
        ui.add_space(6.0);
        self.add_module_row(ui);
    }

    /// Draw one resource module instance and report what its header's actions
    /// menu asked for, if anything.
    fn module_box(
        &mut self,
        ui: &mut Ui,
        st: &State,
        slots: usize,
        graph_h: f32,
        m: &store::ModuleEntry,
    ) -> Option<w::ModuleAction> {
        match m.kind {
            store::ModuleKind::Cpu => self.cpu_box(ui, st, slots, graph_h, m),
            store::ModuleKind::Gpu => self.gpu_box(ui, st, slots, m),
            store::ModuleKind::Memory => self.mem_box(ui, st, slots, m),
            store::ModuleKind::Network => self.net_box(ui, st, slots, m),
            store::ModuleKind::Disk => self.disk_box(ui, st, slots, m),
            // Process-zone kinds are filtered out before this loop; Unknown is
            // dropped by load normalization.
            store::ModuleKind::ProcessDetail
            | store::ModuleKind::Workloads
            | store::ModuleKind::ProcessTable
            | store::ModuleKind::Unknown => None,
        }
    }

    /// The three labels a module header's actions menu shows, in the active
    /// locale. The widget takes them as data so it never localizes anything.
    fn module_menu(&self) -> w::ModuleMenuLabels<'static> {
        let loc = self.loc();
        w::ModuleMenuLabels {
            actions: l10n::text(loc, Key::ModuleActions),
            up: l10n::text(loc, Key::ModuleMoveUp),
            down: l10n::text(loc, Key::ModuleMoveDown),
            remove: l10n::text(loc, Key::BtnRemove),
        }
    }

    /// Apply one header action. `same_column` is true only when the frame drew
    /// two side-by-side columns, where "up" means the previous instance in the
    /// same column; in a single-column frame it means the previous instance in
    /// the list.
    fn apply_module_action(&mut self, id: u64, a: w::ModuleAction, same_column: bool) {
        match a {
            w::ModuleAction::MoveUp => self.cfg.move_module(id, -1, same_column),
            w::ModuleAction::MoveDown => self.cfg.move_module(id, 1, same_column),
            w::ModuleAction::Remove => self.cfg.remove_module(id),
        }
        self.save_cfg();
    }

    /// The zone's Add control: one 24 pt menu button, so it never grows the
    /// zone into the process table and an empty dashboard still has its way
    /// back to a panel.
    fn add_module_row(&mut self, ui: &mut Ui) {
        let loc = self.loc();
        let mut add: Option<store::ModuleKind> = None;
        ui.menu_button(l10n::text(loc, Key::ModuleAdd), |ui| {
            for kind in store::ModuleKind::ALL {
                let name = module_name(loc, kind);
                if ui.button(name).clicked() {
                    add = Some(kind);
                    ui.close();
                }
            }
        });
        if let Some(kind) = add {
            self.cfg.add_module(kind);
            self.save_cfg();
        }
    }

    /// One config write per user action — never per frame.
    fn save_cfg(&mut self) {
        let _ = store::save_config(&self.cfg);
    }

    /// Per-instance collapse and target, the two states a module body owns.
    fn set_module_collapsed(&mut self, id: u64, collapsed: bool) {
        self.cfg.update_module(id, |m| m.collapsed = collapsed);
        self.save_cfg();
    }

    fn set_module_target(&mut self, id: u64, target: Option<String>) {
        self.cfg.update_module(id, |m| m.target = target);
        self.save_cfg();
    }

    fn status_bar(&mut self, ui: &mut Ui, st: &mut State, now: u64) {
        // The whole bar is localized: the state word, the host/no-source label,
        // age, lag and diagnostics, the down/attempt notes, the kill outcome and
        // the update prompt, plus the Settings/Dense/source controls. The raw
        // values (host name, numbers, reason text) stay verbatim.
        let loc = self.loc();
        // The configured host's build, from the live wire state. Kept small
        // and hidden on narrow bars so the fixed control cluster never moves.
        // A version this build cannot read renders as the localized unknown
        // word, never as a version and never as outdated.
        // Safeguard #2: with no live report, the last readable version
        // remembered for the active source stands in, so a DOWN host is
        // still flagged behind instead of reading plain "unknown".
        let live_ver = st.metrics.as_ref().and_then(|m| m.agent_version.as_deref());
        let persisted_ver = self
            .cfg
            .active_source()
            .and_then(|s| s.last_agent_version.as_deref());
        let agent_ver = version::effective_agent_version(live_ver, persisted_ver);
        let agent_parsed = version::agent_version_label(agent_ver);
        // Slice A: the host is compared with the newest release tag the updater
        // fetched, not with this build. A client that is itself behind the
        // release must still flag a host that is further behind, and a host
        // already at the target stays quiet even though the client is older.
        let agent_target = self.agent_target();
        let agent_outdated = version::should_show_agent_notice(
            agent_ver,
            &self.cfg.agent_update_dismissed,
            &agent_target,
        );
        // A small WARN-coloured "!" makes the bar chip an indicator, not just
        // a version readout. The command itself is in Settings > Connection.
        let (agent_label, chip_color) = match (&agent_parsed, agent_outdated) {
            (Some(label), true) => (format!("{label} !"), w::warn()),
            (Some(label), false) => (label.clone(), w::dim()),
            (None, _) => (
                l10n::text(loc, Key::AgentVersionUnknown).to_string(),
                w::dim(),
            ),
        };
        ui.horizontal(|ui| {
            // Half-screen (640px) has no room for every status chip.
            // Age + hover summary stay; sample/tick move to the tooltip.
            // Keyed off the bar's full width, exactly as before the brand:
            // the wordmark below must not move the 720 px boundary.
            let narrow = ui.available_width() < 720.0;
            // Wordmark: the product name at the leading edge, before any
            // connection state, from the single `w::BRAND` constant — never a
            // source name from the wire (that is the host label below). Set in
            // the panel-title font (one step over body, tracked, ACCENT) so the
            // bar reads as this app's header; it costs no row height because
            // the buttons in the row are already taller.
            let mut wordmark = egui::text::LayoutJob::default();
            wordmark.append(
                w::BRAND,
                0.0,
                egui::text::TextFormat {
                    font_id: w::title_font(ui.style()),
                    color: w::accent(),
                    extra_letter_spacing: w::TITLE_TRACKING,
                    ..Default::default()
                },
            );
            ui.label(wordmark);
            // Hairline between the wordmark and the status cluster: a LINE
            // pixel, so the brand reads as the bar's mark rather than as the
            // first chip of the status line.
            let (sep, sep_resp) =
                ui.allocate_exact_size(egui::vec2(1.0, 14.0), egui::Sense::hover());
            ui.painter().rect_filled(sep, 0.0, w::line());
            ui.add_space(1.0);
            let age = st.since_new_sample_ms(now);
            let (label, color) = match (&st.conn, age) {
                (Conn::Connected, Some(a)) if a < STALE_MS => {
                    (l10n::text(loc, Key::ConnLive), w::ok())
                }
                (Conn::Connected, Some(_)) => (l10n::text(loc, Key::ConnStale), w::warn()),
                (Conn::Connected, None) | (Conn::Connecting { .. }, _) => {
                    (l10n::text(loc, Key::ConnConnecting), w::warn())
                }
                (Conn::Down { .. }, _) => (l10n::text(loc, Key::ConnDown), w::bad()),
            };
            // Dot + text (phase 1): no background fill, so no contrast hack.
            // Dot is painted as a circle — no glyph dependency.
            let dot = (egui::vec2(8.0, 8.0), egui::Sense::hover());
            let (rect, _) = ui.allocate_exact_size(dot.0, dot.1);
            ui.painter_at(rect).circle_filled(rect.center(), 3.5, color);
            ui.label(
                RichText::new(format!(" {label} "))
                    .monospace()
                    .strong()
                    .color(color),
            );
            // Live announcement (A-9): the hairline separator's node
            // doubles as the Alert live region (zero layout cost; the
            // bar is full at zoom 2). Its label is the current kill
            // note or connection word, so screen readers announce the
            // flip (live -> stale, a kill result lands) with no focus
            // move.
            let announcement = self.kill_note.clone().unwrap_or_else(|| label.to_string());
            sep_resp.ctx.accesskit_node_builder(sep_resp.id, |node| {
                node.set_role(egui::accesskit::Role::Alert);
                node.set_language(loc.id());
                node.set_label(announcement);
                node.set_live(egui::accesskit::Live::Assertive);
                node.set_bounds(egui::accesskit::Rect {
                    x0: sep.min.x.into(),
                    y0: sep.min.y.into(),
                    x1: sep.max.x.into(),
                    y1: sep.max.y.into(),
                });
            });
            // Metrics hostname when live, else the configured source name,
            // else the empty state. Never a hardcoded host.
            let host = st
                .metrics
                .as_ref()
                .map(|m| m.hostname.clone())
                .or_else(|| self.cfg.active_source().map(|s| s.name.clone()));
            let host = host
                .map(|h| h.to_string())
                .unwrap_or_else(|| l10n::text(loc, Key::NoSource).to_string());
            let host = host.as_str();
            ui.label(RichText::new(host).monospace().strong().color(w::text()));
            // Source entry: the configured host's agent build, from the live
            // wire state, never from a discovery scan. When it is behind this
            // client the hover text names the exact upgrade command, so the
            // indicator is actionable without opening Settings; the notice
            // itself (and its Dismiss) lives in Settings > Connection.
            if !narrow {
                let chip = ui.label(
                    RichText::new(agent_label.clone())
                        .small()
                        .monospace()
                        .color(chip_color),
                );
                if agent_outdated {
                    chip.on_hover_text(l10n::fmt(
                        loc,
                        Key::AgentOutdated,
                        &[
                            &agent_parsed.clone().unwrap_or_default(),
                            &agent_target,
                            &version::agent_upgrade_command(&agent_target),
                            version::AGENT_UPGRADE_JOURNAL_COMMAND,
                        ],
                    ));
                }
            }
            if let Some(a) = age {
                let c = if a < STALE_MS { w::dim() } else { w::warn() };
                // Diagnostics live here, not in the bar: sample time, tick
                // p95 and reconnects join the summary line in the tooltip. The
                // summary line itself is the canonical English support text.
                let reconnects = if st.reconnects > 0 {
                    l10n::fmt(loc, Key::DiagReconnects, &[&st.reconnects.to_string()])
                } else {
                    String::new()
                };
                let diag = match (&st.metrics, st.stats.interval_p(95.0)) {
                    (Some(m), Some(p95)) => l10n::fmt(
                        loc,
                        Key::DiagSampleTick,
                        &[&local_time(m.sampled_at_ms), &view::age(p95), &reconnects],
                    ),
                    (Some(m), None) => {
                        l10n::fmt(loc, Key::DiagSample, &[&local_time(m.sampled_at_ms)])
                    }
                    _ => String::new(),
                };
                // The whole tooltip is composed from the key table — the lag
                // fragment included — so neither Chinese locale can paint an
                // English label inside a localized sentence.
                let tooltip = age_tooltip(
                    loc,
                    st.sample_age_ms(now),
                    &format!("{diag}\n{}", st.summary_line(now)),
                );
                ui.label(
                    RichText::new(l10n::fmt(loc, Key::Age, &[&view::age(a)]))
                        .monospace()
                        .color(c),
                )
                .on_hover_text(tooltip);
            }
            match &st.conn {
                Conn::Down {
                    reason, retry_in, ..
                } => {
                    // The reason is the canonical English diagnostic text.
                    ui.label(
                        RichText::new(l10n::fmt(
                            loc,
                            Key::DownRetry,
                            &[reason, &view::age(retry_in.as_millis() as i64)],
                        ))
                        .monospace()
                        .color(w::bad()),
                    );
                }
                Conn::Connecting { attempt } if *attempt > 1 => {
                    ui.label(
                        RichText::new(l10n::fmt(loc, Key::AttemptN, &[&attempt.to_string()]))
                            .monospace()
                            .color(w::warn()),
                    );
                }
                _ => {}
            }
            // Phase 2 kill outcome (agent reply wins over the local note).
            // Successes expire via kill_visible; refusals persist until the
            // next attempt or a selection change. An agent reply retires the
            // local "kill sent" note. Narrow bars hide transient success and
            // notes; a refusal is safety-critical and always stays visible.
            let show_kill =
                st.kill_visible(now) && (!narrow || st.kill.as_ref().is_some_and(|r| !r.ok));
            if show_kill {
                self.kill_note = None;
            }
            if let Some(r) = st.kill.as_ref().filter(|_| show_kill) {
                let (txt, col) = if r.ok {
                    (
                        l10n::fmt(
                            loc,
                            Key::KillOk,
                            &[&r.pid.to_string(), &r.signal.to_string()],
                        ),
                        w::ok(),
                    )
                } else {
                    let why = r
                        .error
                        .clone()
                        .unwrap_or_else(|| l10n::text(loc, Key::KillErrorFallback).to_string());
                    (
                        l10n::fmt(loc, Key::KillRefused, &[&r.pid.to_string(), &why]),
                        w::bad(),
                    )
                };
                ui.label(RichText::new(txt).monospace().color(col));
            } else if !narrow && let Some(note) = &self.kill_note {
                ui.label(RichText::new(note).monospace().color(w::dim()));
            }
            // Release check outcome: an available release gets a prompt
            // button; a failed check is a quiet note (spec: retry next
            // interval, app runs as before). Store builds have no check.
            #[cfg(not(feature = "store"))]
            match self.update.status() {
                UpdateStatus::Available { version, .. } => {
                    let version = version.clone();
                    ui.label(
                        RichText::new(l10n::fmt(loc, Key::UpdateReadyBar, &[&version]))
                            .monospace()
                            .color(w::warn()),
                    );
                    if ui.button(l10n::text(loc, Key::BtnUpdate)).clicked() {
                        self.update_open = true;
                        self.update.mark_notified();
                    }
                }
                UpdateStatus::Failed(_) if !narrow => {
                    ui.label(
                        RichText::new(l10n::text(loc, Key::UpdateCheckFailed))
                            .monospace()
                            .color(w::dim()),
                    );
                }
                _ => {}
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                // The chord is discoverable rather than hidden: the button's
                // hover text names it, in the platform's own spelling.
                let chord = settings_chord(ui.ctx());
                if ui
                    .button(l10n::text(loc, Key::BtnSettings))
                    .on_hover_text(l10n::fmt(loc, Key::HoverOpenSettings, &[chord]))
                    .clicked()
                {
                    self.open_settings();
                }
                // Spike observations are a per-host history, not a property of
                // the selected process, so the entry lives here beside Settings
                // rather than in the process-scoped detail inspector. One
                // click opens the panel and asks the host for one fresh reply.
                // Hidden in the narrow header: the top bar already tightens
                // its controls there (60s / 5m / Dense), and the window's
                // Close button plus Esc still reach it when it is open.
                if !narrow
                    && ui
                        .button(l10n::text(loc, Key::BtnSpikes))
                        .on_hover_text(l10n::text(loc, Key::SpikeHover))
                        .clicked()
                {
                    self.spikes_open = true;
                    self.request_spike_observations(st);
                }
                // Source picker, only when there is a choice to make.
                // Sits with the other controls, left of Settings.
                if self.cfg.sources.len() > 1 {
                    let mut pick = self.cfg.active.min(self.cfg.sources.len() - 1);
                    let names: Vec<String> =
                        self.cfg.sources.iter().map(|s| s.name.clone()).collect();
                    // Fixed combo id; only the visible label is localized.
                    egui::ComboBox::new("source", l10n::text(loc, Key::ComboSource))
                        .selected_text(&names[pick])
                        .show_ui(ui, |ui| {
                            for (i, n) in names.iter().enumerate() {
                                ui.selectable_value(&mut pick, i, n);
                            }
                        });
                    if pick != self.cfg.active {
                        // Deferred: draw() holds the shared-state lock
                        // across this whole frame, so switching inline
                        // would deadlock. Applied below after drop(st).
                        store::append_log(&format!("picker pick={pick} prev={}", self.cfg.active));
                        self.pending_source = Some(pick);
                    }
                }
                if ui
                    .selectable_label(self.cfg.compact, l10n::text(loc, Key::Dense))
                    .clicked()
                {
                    self.cfg.compact = !self.cfg.compact;
                    let _ = store::save_config(&self.cfg);
                    style_with(ui.ctx(), self.cfg.compact);
                }
                for (s, l) in [(300u32, "5m"), (60, "60s")] {
                    if ui.selectable_label(self.cfg.window_s == s, l).clicked()
                        && self.cfg.window_s != s
                    {
                        self.cfg.window_s = s;
                        let _ = store::save_config(&self.cfg);
                    }
                }
            });
        });
    }

    fn cpu_box(
        &mut self,
        ui: &mut Ui,
        st: &State,
        slots: usize,
        graph_h: f32,
        m: &store::ModuleEntry,
    ) -> Option<w::ModuleAction> {
        let loc = self.loc();
        let mut open = !m.collapsed;
        // The header carries the machine's model so it stays readable while
        // the box is collapsed. None (legacy agent) => label alone.
        let model = st.metrics.as_ref().and_then(|m| m.cpu_model.as_deref());
        let menu = self.module_menu();
        let act = w::panel_module(
            ui,
            l10n::text(loc, Key::PanelTitleCpu),
            model,
            &mut open,
            egui::Id::unique(("module-header", m.id)),
            &menu,
            |ui| {
                let Some(m) = &st.metrics else {
                    ui.label(RichText::new(l10n::text(loc, Key::WaitingForData)).color(w::dim()));
                    return;
                };
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(format!("{:5.1}%", m.cpu_total))
                            .monospace()
                            .strong()
                            .color(w::heat(m.cpu_total / 100.0)),
                    );
                    ui.label(
                        RichText::new(l10n::fmt(
                            loc,
                            Key::Cores,
                            &[&m.cpu_per_core.len().to_string()],
                        ))
                        .monospace()
                        .color(w::dim()),
                    );
                    if let Some(t) = m.cpu_temp_c {
                        ui.label(
                            RichText::new(format!("{t:.0}°C"))
                                .monospace()
                                .color(w::dim()),
                        );
                    }
                    if let Some([a, b, c]) = m.load_avg {
                        ui.label(
                            RichText::new(l10n::fmt(
                                loc,
                                Key::LoadAvg,
                                &[&format!("{a:.2}"), &format!("{b:.2}"), &format!("{c:.2}")],
                            ))
                            .monospace()
                            .color(w::dim()),
                        );
                    }
                    if let Some(u) = m.uptime_s {
                        ui.label(
                            RichText::new(l10n::fmt(loc, Key::Uptime, &[&view::uptime(u)]))
                                .monospace()
                                .color(w::dim()),
                        );
                    }
                });
                let pts: Vec<Point> = st.cpu.iter().copied().collect();
                let vals: Vec<f64> = pts.iter().map(|p| p.1).collect();
                let bands = gap_bands(&point_times(&pts), &gaps_of(st), slots);
                w::graph_with_gaps(ui, &vals, slots, 100.0, graph_h, Some(w::cpu()), &bands);
                ui.add_space(4.0);
                let cols = ((ui.available_width() / 150.0).floor() as usize).clamp(1, 8);
                for (row_i, chunk) in m.cpu_per_core.chunks(cols).enumerate() {
                    ui.columns(cols, |c| {
                        for (j, v) in chunk.iter().enumerate() {
                            let i = row_i * cols + j;
                            w::meter(
                                &mut c[j],
                                &format!("C{i}"),
                                v / 100.0,
                                &format!("{v:3.0}%"),
                                Some(w::cpu()),
                            );
                        }
                    });
                }
            },
        );
        if open == m.collapsed {
            self.set_module_collapsed(m.id, !open);
        }
        act
    }

    fn gpu_box(
        &mut self,
        ui: &mut Ui,
        st: &State,
        slots: usize,
        m: &store::ModuleEntry,
    ) -> Option<w::ModuleAction> {
        let loc = self.loc();
        let Some(all) = st
            .metrics
            .as_ref()
            .and_then(|m| m.gpus.as_ref())
            .filter(|g| !g.is_empty())
        else {
            // A host that reports no GPU keeps today's behaviour: no panel.
            return None;
        };
        // A pinned index draws that GPU only; one the host does not report
        // draws the note, never a fallback to the first device.
        let pinned = m
            .target
            .as_deref()
            .and_then(|t| t.trim().parse::<u32>().ok());
        let gpus: Vec<_> = match pinned {
            Some(idx) => all.iter().filter(|g| g.index == idx).collect(),
            None => all.iter().collect(),
        };
        let missing = pinned.filter(|_| gpus.is_empty());
        let mut open = !m.collapsed;
        // Header carries the first GPU's model (short form, same as the body
        // rows) so it stays readable while the box is collapsed.
        let model = gpus.first().map(|g| w::short_gpu_name(&g.name));
        let menu = self.module_menu();
        let act = w::panel_module(
            ui,
            l10n::text(loc, Key::PanelTitleGpu),
            model,
            &mut open,
            egui::Id::unique(("module-header", m.id)),
            &menu,
            |ui| {
                if let Some(idx) = missing {
                    ui.label(
                        RichText::new(l10n::fmt(
                            loc,
                            Key::ModuleMissingTarget,
                            &[&idx.to_string()],
                        ))
                        .color(w::dim()),
                    );
                    return;
                }
                for (i, g) in gpus.iter().enumerate() {
                    let short = w::short_gpu_name(&g.name);
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(format!("G{} {short}", g.index))
                                .monospace()
                                .strong()
                                .color(w::text()),
                        )
                        .on_hover_text(&g.name);
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if let Some(t) = g.temperature_c {
                                ui.label(
                                    RichText::new(format!("{t:.0}°C"))
                                        .monospace()
                                        .color(w::heat((t / 100.0).clamp(0.0, 1.0))),
                                );
                            }
                        });
                    });
                    w::meter(
                        ui,
                        l10n::text(loc, Key::MeterLoadGpu),
                        g.utilization_gpu_pct as f32 / 100.0,
                        &format!("{}%", g.utilization_gpu_pct),
                        Some(w::gpu()),
                    );
                    let vram = if g.mem_total_bytes == 0 {
                        0.0
                    } else {
                        g.mem_used_bytes as f32 / g.mem_total_bytes as f32
                    };
                    w::meter_with_hover(
                        ui,
                        l10n::text(loc, Key::MeterVram),
                        vram,
                        &format!(
                            "{} / {}",
                            view::bytes(g.mem_used_bytes),
                            view::bytes(g.mem_total_bytes)
                        ),
                        Some(w::gpu()),
                        Some(l10n::text(loc, Key::HoverVram)),
                    );
                    if let Some(ring) = st.gpu_pct.get(&g.history_key()) {
                        let pts: Vec<Point> = ring.iter().copied().collect();
                        let vals: Vec<f64> = pts.iter().map(|p| p.1).collect();
                        let bands = gap_bands(&point_times(&pts), &gaps_of(st), slots);
                        w::graph_with_gaps(ui, &vals, slots, 100.0, 24.0, Some(w::gpu()), &bands);
                    }
                    // VRAM history (ring added in history.rs, same clock).
                    // No label line: 24+18 keeps the box compact for half-screen.
                    if let Some(ring) = st.gpu_mem_pct.get(&g.history_key()) {
                        let pts: Vec<Point> = ring.iter().copied().collect();
                        let vals: Vec<f64> = pts.iter().map(|p| p.1).collect();
                        let bands = gap_bands(&point_times(&pts), &gaps_of(st), slots);
                        w::graph_with_gaps(ui, &vals, slots, 100.0, 18.0, Some(w::gpu()), &bands);
                    }
                    if i + 1 < gpus.len() {
                        ui.add_space(4.0);
                    }
                }
            },
        );
        if open == m.collapsed {
            self.set_module_collapsed(m.id, !open);
        }
        act
    }

    fn mem_box(
        &mut self,
        ui: &mut Ui,
        st: &State,
        slots: usize,
        m: &store::ModuleEntry,
    ) -> Option<w::ModuleAction> {
        let loc = self.loc();
        let mut open = !m.collapsed;
        let menu = self.module_menu();
        let act = w::panel_module(
            ui,
            l10n::text(loc, Key::PanelTitleMem),
            None,
            &mut open,
            egui::Id::unique(("module-header", m.id)),
            &menu,
            |ui| {
                let Some(m) = &st.metrics else { return };
                let f = |u: u64, t: u64| if t == 0 { 0.0 } else { u as f32 / t as f32 };
                w::meter(
                    ui,
                    l10n::text(loc, Key::MeterUsed),
                    f(m.mem_used, m.mem_total),
                    &format!("{} / {}", view::bytes(m.mem_used), view::bytes(m.mem_total)),
                    Some(w::mem()),
                );
                w::meter(
                    ui,
                    l10n::text(loc, Key::MeterSwap),
                    f(m.swap_used, m.swap_total),
                    &format!(
                        "{} / {}",
                        view::bytes(m.swap_used),
                        view::bytes(m.swap_total)
                    ),
                    Some(w::mem()),
                );
                let pts: Vec<Point> = st.mem_pct.iter().copied().collect();
                let vals: Vec<f64> = pts.iter().map(|p| p.1).collect();
                let bands = gap_bands(&point_times(&pts), &gaps_of(st), slots);
                w::graph_with_gaps(ui, &vals, slots, 100.0, 24.0, Some(w::mem()), &bands);
                // Swap history was already tracked in State, just not drawn.
                // Only drawn when swap exists, to save vertical room.
                if m.swap_total > 0 {
                    let spts: Vec<Point> = st.swap_pct.iter().copied().collect();
                    let svals: Vec<f64> = spts.iter().map(|p| p.1).collect();
                    let sbands = gap_bands(&point_times(&spts), &gaps_of(st), slots);
                    // Amber (DISK) reads as swap/disk-backed, distinct from RAM green.
                    w::graph_with_gaps(ui, &svals, slots, 100.0, 18.0, Some(w::disk()), &sbands);
                }
            },
        );
        if open == m.collapsed {
            self.set_module_collapsed(m.id, !open);
        }
        act
    }

    fn net_box(
        &mut self,
        ui: &mut Ui,
        st: &State,
        slots: usize,
        m: &store::ModuleEntry,
    ) -> Option<w::ModuleAction> {
        let loc = self.loc();
        let mut open = !m.collapsed;
        let menu = self.module_menu();
        // The picker's write lands after the draw: mutating the list mid-frame
        // would be invisible to this frame's own `m` snapshot anyway, and one
        // write per action is the rule.
        let mut pick_new: Option<String> = None;
        let act = w::panel_module(
            ui,
            l10n::text(loc, Key::PanelTitleNet),
            None,
            &mut open,
            egui::Id::unique(("module-header", m.id)),
            &menu,
            |ui| {
                let ifaces = st.interfaces();
                if ifaces.is_empty() {
                    return;
                }
                // A pinned interface is used only while the host reports it; a
                // missing one draws the note and never falls back to another
                // NIC, so two instances pinned to two interfaces can never
                // silently become the same graph.
                let present = m.target.clone().filter(|t| ifaces.contains(t));
                let missing = m.target.clone().filter(|t| !ifaces.contains(t));
                if let Some(t) = &missing {
                    ui.label(
                        RichText::new(l10n::fmt(loc, Key::ModuleMissingTarget, &[t]))
                            .color(w::dim()),
                    );
                }
                let cur = present.unwrap_or_else(|| ifaces[0].clone());
                let mut pick = cur.clone();
                egui::ComboBox::new(
                    egui::Id::unique(("module-iface", m.id)),
                    l10n::text(loc, Key::LabelInterface),
                )
                .selected_text(&pick)
                .show_ui(ui, |ui| {
                    for i in &ifaces {
                        ui.selectable_value(&mut pick, i.clone(), i);
                    }
                });
                if pick != cur {
                    pick_new = Some(pick.clone());
                }
                if ui
                    .checkbox(&mut self.cfg.log_scale, l10n::text(loc, Key::LogScale))
                    .changed()
                {
                    self.save_cfg();
                }
                if missing.is_some() {
                    ui.label(RichText::new(l10n::text(loc, Key::MeterMeasuring)).color(w::dim()));
                    return;
                }
                let Some(ring) = st.net.get(&pick) else {
                    ui.label(RichText::new(l10n::text(loc, Key::MeterMeasuring)).color(w::dim()));
                    return;
                };
                let take = slots.min(ring.len());
                let recent: Vec<_> = ring.iter().skip(ring.len() - take).copied().collect();
                let times: Vec<u64> = recent.iter().map(|r| r.t_ms).collect();
                let bands = gap_bands(&times, &gaps_of(st), slots);
                for (arrow, color, sel) in [("rx", w::rx(), true), ("tx", w::tx(), false)] {
                    let linear: Vec<f64> = recent
                        .iter()
                        .map(|r| if sel { r.rx_bps } else { r.tx_bps })
                        .collect();
                    let peak_lin = linear.iter().copied().fold(0.0, f64::max).max(1024.0);
                    let now = linear.last().copied().unwrap_or(0.0);
                    // Log transform only when toggled; labels stay linear.
                    let (vals, peak) = if self.cfg.log_scale {
                        let vals: Vec<f64> = linear.iter().map(|v| v.max(1.0).log10()).collect();
                        let peak = vals.iter().copied().fold(0.0, f64::max).max(3.0);
                        (vals, peak)
                    } else {
                        (linear, peak_lin)
                    };
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(format!("{arrow} {:>11}", view::rate_bits(now)))
                                .monospace()
                                .color(color),
                        );
                        ui.label(
                            RichText::new(l10n::fmt(loc, Key::Peak, &[&view::rate_bits(peak_lin)]))
                                .monospace()
                                .color(w::dim()),
                        );
                    });
                    w::graph_with_gaps(ui, &vals, slots, peak, 30.0, Some(color), &bands);
                }
            },
        );
        if let Some(t) = pick_new {
            self.set_module_target(m.id, Some(t));
        }
        if open == m.collapsed {
            self.set_module_collapsed(m.id, !open);
        }
        act
    }

    fn disk_box(
        &mut self,
        ui: &mut Ui,
        st: &State,
        slots: usize,
        m: &store::ModuleEntry,
    ) -> Option<w::ModuleAction> {
        let loc = self.loc();
        let mut open = !m.collapsed;
        let menu = self.module_menu();
        // The picker's write lands after the draw (one write per action).
        let mut pick_new: Option<Option<String>> = None;
        let act = w::panel_module(
            ui,
            l10n::text(loc, Key::PanelTitleDisk),
            None,
            &mut open,
            egui::Id::unique(("module-header", m.id)),
            &menu,
            |ui| {
                // A pinned instance shows that one disk — its meter and its
                // graphs. An unpinned one keeps today's rule: fullest first,
                // capped at four meters, graphs on the busiest disk.
                let pinned = m.target.clone();
                let mut disks: Vec<_> = st.disks.iter().filter(|d| d.total > 0).collect();
                if let Some(t) = &pinned {
                    disks.retain(|d| disk_matches(&d.name, t));
                } else {
                    // Fullest first: the disks most likely to need attention
                    // stay visible. The graphs below carry the live rates, so
                    // per-disk text lines are gone.
                    disks.sort_by(|a, b| {
                        let fa = a.total.saturating_sub(a.available) as f64 / a.total as f64;
                        let fb = b.total.saturating_sub(b.available) as f64 / b.total as f64;
                        fb.partial_cmp(&fa)
                            .unwrap_or(std::cmp::Ordering::Equal)
                            .then(a.name.cmp(&b.name))
                    });
                }
                if let Some(t) = &pinned
                    && disks.is_empty()
                {
                    // A target this host does not report reads as the note plus
                    // this kind's normal empty state — never another disk's
                    // numbers.
                    ui.label(
                        RichText::new(l10n::fmt(loc, Key::ModuleMissingTarget, &[t]))
                            .color(w::dim()),
                    );
                } else if pinned.is_none() && disks.is_empty() {
                    ui.label(RichText::new(l10n::text(loc, Key::WaitingForData)).color(w::dim()));
                }
                let cap = if pinned.is_some() { 1 } else { 4 };
                for d in disks.iter().take(cap) {
                    let used = d.total.saturating_sub(d.available);
                    let name: String = d.name.trim_start_matches("/dev/").chars().take(8).collect();
                    w::meter(
                        ui,
                        &name,
                        used as f32 / d.total as f32,
                        &format!("{} / {}", view::bytes(used), view::bytes(d.total)),
                        Some(w::disk()),
                    );
                }
                if pinned.is_none() && disks.len() > 4 {
                    ui.label(
                        RichText::new(l10n::fmt(
                            loc,
                            Key::MoreCount,
                            &[&(disks.len() - 4).to_string()],
                        ))
                        .monospace()
                        .color(w::dim()),
                    );
                }
                // r/w history graphs for this instance's disk (its pinned
                // target, or the busiest one when it has none). A pinned target
                // the host does not report draws no graphs and no fallback.
                let picked: Option<&str> = match &pinned {
                    Some(t) => st
                        .disk_io
                        .keys()
                        .find(|k| disk_matches(k, t))
                        .map(String::as_str),
                    None => pick_disk(&st.disk_io, None),
                };
                if let Some(picked) = picked
                    && let Some(ring) = st.disk_io.get(picked)
                {
                    let name = picked;
                    let take = slots.min(ring.len());
                    if take > 1 {
                        // Picker state, resolved once for both graph rows. The
                        // ComboBox itself lives in the read row below: a picker
                        // row of its own would push these graphs under the
                        // scroll fold at 1000 px (see renders test).
                        let mut names: Vec<String> = st.disk_io.keys().cloned().collect();
                        names.sort();
                        let current = pinned
                            .clone()
                            .filter(|d| st.disk_io.keys().any(|k| disk_matches(k, d)));
                        let mut pick = current.clone();
                        let selected = current
                            .clone()
                            .unwrap_or_else(|| l10n::text(loc, Key::DiskAuto).to_string());
                        // No choice, no picker: mirrors the host picker rule.
                        let show_pick = names.len() > 1;
                        let recent: Vec<_> = ring.iter().skip(ring.len() - take).copied().collect();
                        let times: Vec<u64> = recent.iter().map(|r| r.t_ms).collect();
                        let bands = gap_bands(&times, &gaps_of(st), slots);
                        for (arrow, color, sel) in [("r", w::rx(), true), ("w", w::tx(), false)] {
                            let linear: Vec<f64> = recent
                                .iter()
                                .map(|r| if sel { r.rx_bps } else { r.tx_bps })
                                .collect();
                            let peak_lin = linear.iter().copied().fold(0.0, f64::max).max(1024.0);
                            let now = linear.last().copied().unwrap_or(0.0);
                            let (vals, peak) = if self.cfg.log_scale {
                                let vals: Vec<f64> =
                                    linear.iter().map(|v| v.max(1.0).log10()).collect();
                                let peak = vals.iter().copied().fold(0.0, f64::max).max(3.0);
                                (vals, peak)
                            } else {
                                (linear, peak_lin)
                            };
                            ui.horizontal(|ui| {
                                if show_pick && arrow == "r" {
                                    egui::ComboBox::new(
                                        egui::Id::unique(("module-disk", m.id)),
                                        l10n::text(loc, Key::ComboDisk),
                                    )
                                    .selected_text(&selected)
                                    .show_ui(ui, |ui| {
                                        ui.selectable_value(
                                            &mut pick,
                                            None,
                                            l10n::text(loc, Key::DiskAuto),
                                        );
                                        for name in &names {
                                            ui.selectable_value(
                                                &mut pick,
                                                Some(name.clone()),
                                                name,
                                            );
                                        }
                                    });
                                    if pick != current {
                                        pick_new = Some(pick.clone());
                                    }
                                }
                                ui.label(
                                    RichText::new(format!(
                                        "{name} {arrow} {:>10}",
                                        view::bytes(now as u64)
                                    ))
                                    .monospace()
                                    .color(color),
                                );
                                ui.label(
                                    RichText::new(l10n::fmt(
                                        loc,
                                        Key::Peak,
                                        &[&view::bytes(peak_lin as u64)],
                                    ))
                                    .monospace()
                                    .color(w::dim()),
                                );
                            });
                            w::graph_with_gaps(ui, &vals, slots, peak, 18.0, Some(color), &bands);
                        }
                    }
                }
            },
        );
        if let Some(t) = pick_new {
            self.set_module_target(m.id, t);
        }
        if open == m.collapsed {
            self.set_module_collapsed(m.id, !open);
        }
        act
    }

    /// The process zone: the process-detail, workload and process-table
    /// instances in list order, drawn below the resource zone from the same
    /// ordered module list.
    ///
    /// Consecutive table-style instances (workloads / process table) share one
    /// group scroll area — the scroll the two panes shared before they joined
    /// the module list — while each keeps its own inner table scroll. A detail
    /// instance draws outside the group where it stands, so reordering a
    /// process module changes what the dashboard shows. A header action is
    /// applied once after the frame, so the snapshot list is never mutated while
    /// it is being drawn.
    fn process_zone(&mut self, ui: &mut Ui, st: &State, slots: usize) {
        let modules: Vec<store::ModuleEntry> = self
            .cfg
            .module_list()
            .into_iter()
            .filter(|m| m.kind.zone() == store::ModuleZone::Process)
            .collect();
        self.group_scroll_max = 0.0;
        if modules.is_empty() {
            return;
        }
        let detail_count = modules
            .iter()
            .filter(|m| m.kind == store::ModuleKind::ProcessDetail)
            .count();
        // One table drives the shared keyboard shortcuts (Up/Down, Esc, `P`,
        // `/`), exactly as the single table did; every table still paints the
        // shared selection and selects on click/Space.
        let mut first_table = true;
        // Which filter field holds the keyboard, across every table instance.
        let any_filter_focus = modules.iter().any(|mm| {
            mm.kind == store::ModuleKind::ProcessTable
                && ui.memory(|mem| mem.has_focus(egui::Id::unique(("proc-filter", mm.id))))
        });
        let mut action: Option<(u64, w::ModuleAction)> = None;
        let mut i = 0usize;
        while i < modules.len() {
            match modules[i].kind {
                store::ModuleKind::ProcessDetail => {
                    self.proc_detail_box(ui, st, slots, &modules[i], detail_count > 1, &mut action);
                    i += 1;
                }
                store::ModuleKind::Workloads | store::ModuleKind::ProcessTable => {
                    let start = i;
                    while i < modules.len()
                        && matches!(
                            modules[i].kind,
                            store::ModuleKind::Workloads | store::ModuleKind::ProcessTable
                        )
                    {
                        i += 1;
                    }
                    let run = &modules[start..i];
                    // Reserve room for any process module that follows this
                    // table run (a detail instance placed below the tables
                    // must still draw in list order). The default list ends
                    // with the process table, so this reserve is zero there.
                    let trailing: f32 = modules[i..]
                        .iter()
                        .map(|m| self.process_module_reserve(m))
                        .sum();
                    // Capture the viewport height before the group so the
                    // short-window rule and the proc cap are sized from what is
                    // actually visible (the rule the two-pane group used).
                    let group_h = (ui.available_height() - trailing).max(0.0);
                    let row_h = (ui.text_style_height(&egui::TextStyle::Monospace) + 4.0)
                        .max(crate::theme::INTERACTIVE_MIN_H);
                    let salt = ("tables", run[0].id);
                    let group_out = egui::ScrollArea::vertical()
                        .id_salt(salt)
                        .max_height(group_h)
                        .auto_shrink([false, true])
                        .show(ui, |ui| {
                            let y0 = ui.cursor().min.y;
                            for (j, m) in run.iter().enumerate() {
                                match m.kind {
                                    store::ModuleKind::Workloads => {
                                        self.workloads_box(ui, st, group_h, m, &mut action);
                                    }
                                    store::ModuleKind::ProcessTable => {
                                        // A table inherits the clicked
                                        // workload filters of every workload
                                        // instance that precedes it in the
                                        // process-zone list. The default list
                                        // has one roll-up above one table,
                                        // which is exactly the behaviour before
                                        // the panes joined the list.
                                        let idx = start + j;
                                        let filters: Vec<(u64, String)> = modules[..idx]
                                            .iter()
                                            .filter(|w| w.kind == store::ModuleKind::Workloads)
                                            .filter_map(|w| w.filter.clone().map(|k| (w.id, k)))
                                            .collect();
                                        let done = ui.cursor().min.y - y0;
                                        // Share what the earlier modules
                                        // leave among the process tables
                                        // still to draw (minus each one's own
                                        // chrome), with a floor so a short
                                        // window scrolls the group instead of
                                        // squeezing. With one table this is the
                                        // original group rule unchanged.
                                        let remaining_tables = run[j..]
                                            .iter()
                                            .filter(|x| x.kind == store::ModuleKind::ProcessTable)
                                            .count()
                                            .max(1)
                                            as f32;
                                        // Workload roll-ups still to come in
                                        // this run keep their own height too,
                                        // so a roll-up moved below a table
                                        // still draws in list order.
                                        let future_workloads: f32 = run[j + 1..]
                                            .iter()
                                            .filter(|x| x.kind == store::ModuleKind::Workloads)
                                            .map(|x| if x.collapsed { 30.0 } else { 260.0 })
                                            .sum();
                                        let proc_cap = ((group_h
                                            - done
                                            - future_workloads
                                            - self.proc_chrome * remaining_tables)
                                            / remaining_tables)
                                            .max(if remaining_tables > 1.0 {
                                                row_h
                                            } else {
                                                row_h * 8.0
                                            });
                                        let y1 = ui.cursor().min.y;
                                        let driver = first_table;
                                        first_table = false;
                                        let tbl = self.proc_box(
                                            ui,
                                            st,
                                            proc_cap,
                                            m,
                                            driver,
                                            any_filter_focus,
                                            &filters,
                                            &mut action,
                                        );
                                        if tbl.viewport > 0.0 {
                                            self.proc_chrome =
                                                (ui.cursor().min.y - y1) - tbl.viewport;
                                        }
                                    }
                                    _ => {}
                                }
                            }
                        });
                    self.group_scroll_max =
                        (group_out.content_size.y - group_out.inner_rect.height()).max(0.0);
                }
                _ => i += 1,
            }
        }
        if let Some((id, a)) = action {
            self.apply_module_action(id, a, false);
        }
    }

    /// Rough height reserved for a process module drawn after a table run, so
    /// a module the operator moved below the tables still gets its own space
    /// in list order instead of being squeezed to nothing by the group scroll.
    fn process_module_reserve(&self, m: &store::ModuleEntry) -> f32 {
        match m.kind {
            store::ModuleKind::ProcessDetail => {
                if self.selected.is_none() {
                    0.0
                } else if m.collapsed {
                    30.0
                } else {
                    260.0
                }
            }
            store::ModuleKind::Workloads => {
                if m.collapsed {
                    30.0
                } else {
                    260.0
                }
            }
            _ => 0.0,
        }
    }

    /// Compact per-process detail. Hidden unless a row is selected; never
    /// blocks the 1 s loop (the client task fills `st.proc_detail` at 1 Hz
    /// while a pid is selected). While the first reply is still in flight
    /// it shows "waiting for data" like the other boxes; "no detail" means
    /// a reply arrived for a different pid (stale after a fast reselect).
    /// The Kill action lives in this header so the table below never
    /// reflows when the selection changes. Every instance follows the one
    /// shared selection (there is one 1 Hz poll); when more than one instance
    /// is on the dashboard, the first line says so.
    fn proc_detail_box(
        &mut self,
        ui: &mut Ui,
        st: &State,
        slots: usize,
        m: &store::ModuleEntry,
        shared_note: bool,
        action: &mut Option<(u64, w::ModuleAction)>,
    ) {
        let Some(pid) = self.selected else { return };
        let loc = self.loc();
        let mut open = !m.collapsed;
        let menu = self.module_menu();
        let title = l10n::text(loc, Key::PanelTitleProcDetail);
        let act = w::panel_module(
            ui,
            title,
            None,
            &mut open,
            egui::Id::unique(("module-header", m.id)),
            &menu,
            |ui| {
                if shared_note {
                    ui.label(
                        RichText::new(l10n::text(loc, Key::ModuleDetailShared))
                            .small()
                            .color(w::dim()),
                    );
                }
                let row = st
                    .procs
                    .as_ref()
                    .and_then(|pp| pp.rows.iter().find(|r| r.pid == pid));
                let detail = st.proc_detail.as_ref().filter(|d| d.process.pid == pid);
                let mem_total = st.metrics.as_ref().map(|m| m.mem_total).unwrap_or(0).max(1);
                // A read-only credential is never asked for per-process detail
                // (the agent would refuse every request), so the pane states
                // that instead of rendering an empty inspector that reads as a
                // broken selection, and the Kill action is disabled.
                let read_only = st.scope_read_only;
                // Identity prefers the detail reply, falls back to the list row
                // (which knows the /etc/passwd name too) so the header and the
                // Kill action render while the first reply is still in flight.
                // The CPU/MEM readout needs the reply and waits for it.
                let (name, user, state_str) = match (&detail, &row) {
                    (Some(d), _) => {
                        let p = &d.process;
                        let name = if !p.name.is_empty() {
                            p.name.clone()
                        } else {
                            row.as_ref().map(|r| r.name.clone()).unwrap_or_default()
                        };
                        let user = match row.as_ref() {
                            Some(r) if !r.user.is_empty() => r.user.clone(),
                            _ if p.user_id != 0 => p.user_id.to_string(),
                            _ => String::new(),
                        };
                        let state_str = if !p.status.is_empty() {
                            p.status.clone()
                        } else {
                            row.as_ref().map(|r| r.state.clone()).unwrap_or_default()
                        };
                        (name, user, state_str)
                    }
                    (None, Some(r)) => (r.name.clone(), r.user.clone(), r.state.clone()),
                    (None, None) => (String::new(), String::new(), String::new()),
                };
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(format!("{pid} {name} {user} {state_str}"))
                            .monospace()
                            .strong()
                            .color(w::text()),
                    );
                    if let Some(d) = detail.as_ref() {
                        let p = &d.process;
                        let memf = p.mem_bytes as f32 * 100.0 / mem_total as f32;
                        ui.label(
                            RichText::new(format!(
                                "{:.1}% {:.1}% {}",
                                p.cpu_usage,
                                memf,
                                view::bytes(p.mem_bytes)
                            ))
                            .monospace()
                            .color(w::heat((p.cpu_usage / 100.0).clamp(0.0, 1.0))),
                        );
                    }
                    // Kill, on demand only: enabled for a non-root row that
                    // carries a start time. Clicking opens the confirm dialog;
                    // the signal always goes via the dialog. A read-only
                    // credential never reaches the kill path, so the control is
                    // disabled and its hover text says why.
                    if let Some(r) = row.as_ref() {
                        let gate = kill_gate(&r.user, r.start_time_ms, read_only);
                        let host = self
                            .cfg
                            .active_source()
                            .map(|s| s.name.clone())
                            .unwrap_or_else(|| l10n::text(loc, Key::ThisHost).to_string());
                        let hint = match gate {
                            Err(k) => l10n::text(loc, k).to_string(),
                            Ok(()) => l10n::fmt(loc, Key::KillHintOnHost, &[&host]),
                        };
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui
                                .add_enabled(
                                    gate.is_ok(),
                                    egui::Button::new(l10n::text(loc, Key::BtnKill)),
                                )
                                .on_hover_text(l10n::fmt(
                                    loc,
                                    Key::KillHover,
                                    &[&hint, &r.pid.to_string()],
                                ))
                                .clicked()
                            {
                                self.kill_confirm = Some(KillConfirm {
                                    pid: r.pid,
                                    name: r.name.clone(),
                                    start_time_ms: r.start_time_ms,
                                });
                            }
                        });
                    }
                });
                // Body: CPU history once the reply backs this pid, else the
                // waiting/stale copy shared with the other boxes.
                match detail.as_ref() {
                    Some(d) => {
                        let p = &d.process;
                        // Command (truncated display) plus Copy for the full text.
                        if !p.command.is_empty() && p.command != name {
                            ui.horizontal(|ui| {
                                let cmd: String = p.command.chars().take(120).collect();
                                let cmd = if p.command.chars().count() > 120 {
                                    format!("{cmd}…")
                                } else {
                                    cmd
                                };
                                ui.label(RichText::new(cmd).monospace().color(w::dim()));
                                if ui
                                    .button(l10n::text(loc, Key::BtnCopy))
                                    .on_hover_text(l10n::text(loc, Key::HoverCopyCommand))
                                    .clicked()
                                {
                                    ui.ctx().copy_text(p.command.clone());
                                }
                            });
                        }
                        // Facts row 1: counts + CPU time. The threads/fds/ppid
                        // order is asserted by the exe test.
                        let mut facts = vec![l10n::fmt(
                            loc,
                            Key::FactsThreads,
                            &[&p.thread_count.to_string()],
                        )];
                        if let Some(fds) = p.fd_count {
                            facts.push(l10n::fmt(loc, Key::FactsFds, &[&fds.to_string()]));
                        }
                        if let Some(ppid) = p.parent_pid {
                            facts.push(l10n::fmt(loc, Key::FactsPpid, &[&ppid.to_string()]));
                        }
                        facts.push(l10n::fmt(
                            loc,
                            Key::FactsCpu,
                            &[&view::cpu_time(
                                p.cpu_time_user.saturating_add(p.cpu_time_system),
                            )],
                        ));
                        ui.label(RichText::new(facts.join(" · ")).monospace().color(w::dim()));
                        // Facts row 2: memory + I/O. r/w stay adjacent (exe test).
                        let mut mem = vec![l10n::fmt(
                            loc,
                            Key::FactsVmem,
                            &[&view::bytes(p.virtual_mem_bytes)],
                        )];
                        if let Some(s) = p.shared_mem_bytes {
                            mem.push(l10n::fmt(loc, Key::FactsShared, &[&view::bytes(s)]));
                        }
                        match (p.read_bytes, p.write_bytes) {
                            (Some(r), Some(wr)) => mem.push(l10n::fmt(
                                loc,
                                Key::FactsReadWrite,
                                &[&view::bytes(r), &view::bytes(wr)],
                            )),
                            (Some(r), None) => {
                                mem.push(l10n::fmt(loc, Key::FactsRead, &[&view::bytes(r)]))
                            }
                            (None, Some(wr)) => {
                                mem.push(l10n::fmt(loc, Key::FactsWritten, &[&view::bytes(wr)]))
                            }
                            (None, None) => {}
                        }
                        ui.label(RichText::new(mem.join(" · ")).monospace().color(w::dim()));
                        // Facts row 3: origin, plus the workload boundary the
                        // process belongs to so a container row names itself
                        // here too, not only in the table.
                        let mut origin = vec![l10n::fmt(
                            loc,
                            Key::FactsStarted,
                            &[&local_datetime(p.start_time)],
                        )];
                        if let Some(r) = row.as_ref()
                            && let Some((label, _)) = workload_fact(&r.cgroup, st, loc)
                        {
                            origin.push(l10n::fmt(loc, Key::FactsWorkload, &[&label]));
                        }
                        if let Some(cwd) = p.working_directory.as_ref().filter(|c| !c.is_empty()) {
                            origin.push(l10n::fmt(loc, Key::FactsCwd, &[cwd]));
                        }
                        ui.label(
                            RichText::new(origin.join(" · "))
                                .monospace()
                                .color(w::dim()),
                        );
                        if let Some(exe) = p.executable_path.as_ref().filter(|e| !e.is_empty()) {
                            ui.label(RichText::new(exe).monospace().color(w::dim()));
                        }
                        // Children on one row; click jumps the selection there.
                        if !p.child_processes.is_empty() {
                            ui.horizontal(|ui| {
                                ui.label(
                                    RichText::new(l10n::text(loc, Key::ChildrenHeader))
                                        .monospace()
                                        .color(w::dim()),
                                );
                                for c in p.child_processes.iter().take(4) {
                                    if ui
                                        .selectable_label(false, format!("{} {}", c.pid, c.name))
                                        .clicked()
                                    {
                                        self.selected = Some(c.pid);
                                    }
                                }
                                if p.child_processes.len() > 4 {
                                    ui.label(
                                        RichText::new(l10n::fmt(
                                            loc,
                                            Key::MoreCount,
                                            &[&(p.child_processes.len() - 4).to_string()],
                                        ))
                                        .monospace()
                                        .color(w::dim()),
                                    );
                                }
                            });
                        }
                        // Top threads by CPU time, capped.
                        if !p.threads.is_empty() {
                            let mut th: Vec<_> = p.threads.iter().collect();
                            th.sort_by(|a, b| {
                                let ta = a.cpu_time_user.saturating_add(a.cpu_time_system);
                                let tb = b.cpu_time_user.saturating_add(b.cpu_time_system);
                                tb.cmp(&ta).then(a.tid.cmp(&b.tid))
                            });
                            ui.label(
                                RichText::new(l10n::text(loc, Key::ThreadHeader))
                                    .monospace()
                                    .color(w::dim()),
                            );
                            for t in th.iter().take(5) {
                                let cpu = view::cpu_time(
                                    t.cpu_time_user.saturating_add(t.cpu_time_system),
                                );
                                let row = if t.name.is_empty() {
                                    format!("{} {} {cpu}", t.tid, view::state_letter(&t.status))
                                } else {
                                    format!(
                                        "{} {} {} {cpu}",
                                        t.tid,
                                        t.name,
                                        view::state_letter(&t.status)
                                    )
                                };
                                ui.label(RichText::new(row).monospace().color(w::dim()));
                            }
                            if th.len() > 5 {
                                ui.label(
                                    RichText::new(l10n::fmt(
                                        loc,
                                        Key::MoreCount,
                                        &[&(th.len() - 5).to_string()],
                                    ))
                                    .monospace()
                                    .color(w::dim()),
                                );
                            }
                        }
                        // CPU + RSS graphs side by side: no added height.
                        let cpu_pts: Vec<Point> = st.proc_detail_cpu.iter().copied().collect();
                        let cpu_vals: Vec<f64> = cpu_pts.iter().map(|pt| pt.1).collect();
                        let cpu_bands = gap_bands(&point_times(&cpu_pts), &gaps_of(st), slots);
                        if cpu_vals.is_empty() {
                            ui.label(
                                RichText::new(l10n::text(loc, Key::NoDetail))
                                    .monospace()
                                    .color(w::dim()),
                            );
                        } else {
                            let mem_pts: Vec<Point> = st.proc_detail_mem.iter().copied().collect();
                            let mem_vals: Vec<f64> = mem_pts.iter().map(|pt| pt.1).collect();
                            let mem_bands = gap_bands(&point_times(&mem_pts), &gaps_of(st), slots);
                            let mem_peak = mem_vals.iter().copied().fold(0.0, f64::max);
                            ui.columns(2, |c| {
                                w::graph_with_gaps(
                                    &mut c[0],
                                    &cpu_vals,
                                    slots,
                                    100.0,
                                    40.0,
                                    Some(w::cpu()),
                                    &cpu_bands,
                                );
                                w::graph_with_gaps(
                                    &mut c[1],
                                    &mem_vals,
                                    slots,
                                    mem_peak,
                                    40.0,
                                    Some(w::mem()),
                                    &mem_bands,
                                );
                            });
                        }
                    }
                    None if read_only => {
                        ui.label(
                            RichText::new(l10n::text(loc, Key::DetailReadOnly))
                                .monospace()
                                .color(w::dim()),
                        );
                    }
                    None if st.proc_detail.is_none() => {
                        ui.label(
                            RichText::new(l10n::text(loc, Key::WaitingForData)).color(w::dim()),
                        );
                    }
                    None => {
                        ui.label(
                            RichText::new(l10n::text(loc, Key::NoDetail))
                                .monospace()
                                .color(w::dim()),
                        );
                    }
                }
            },
        );
        if let Some(a) = act {
            *action = Some((m.id, a));
        }
        let collapsed = !open;
        if collapsed != m.collapsed {
            self.set_module_collapsed(m.id, collapsed);
        }
    }

    /// Workload roll-up: one row per cgroup boundary (container, unit, host),
    /// summed from the current process sample. Clicking a row filters the
    /// process table to that workload; clicking the active row clears it. The
    /// clicked workload filter and the sort preset are per-instance and
    /// persisted on this module entry.
    fn workloads_box(
        &mut self,
        ui: &mut Ui,
        st: &State,
        viewport_h: f32,
        m: &store::ModuleEntry,
        action: &mut Option<(u64, w::ModuleAction)>,
    ) -> LinkedTable {
        let loc = self.loc();
        if st.procs.is_none() || st.workloads.is_empty() {
            return LinkedTable::NONE;
        }
        // Short window: the process table matters more than the roll-up, and
        // the pane would push its first rows offscreen (seen at 480x420).
        // Measured on the viewport, not the (unbounded) group scroll height.
        if viewport_h < 240.0 {
            return LinkedTable::NONE;
        }
        let mut open = !m.collapsed;
        let mem_total = st.metrics.as_ref().map(|m| m.mem_total).unwrap_or(0).max(1);
        let mut scroll = LinkedTable::NONE;
        let (mut sort_key, mut sort_desc) = wl_sort_preset(m);
        let orig_sort = (sort_key, sort_desc);
        let mut pick: Option<String> = None;
        let menu = self.module_menu();
        // The heading carries the accounting note as hover text and as the
        // AccessKit description, not as a longer title: the pane sits centred,
        // and a long second clause runs under a floating Settings window at
        // 960 px. The note is what tells a reader the memory columns are a sum
        // over a cgroup boundary rather than the container runtime's own
        // figure (issue 58).
        let title = l10n::text(loc, Key::PanelTitleWorkloads);
        let note = l10n::text(loc, Key::HoverWorkloadRss);
        let act = w::panel_module_with_note(
            ui,
            title,
            note,
            &mut open,
            egui::Id::unique(("module-header", m.id)),
            &menu,
            |ui| {
                let row_h = (ui.text_style_height(&egui::TextStyle::Monospace) + 4.0)
                    .max(crate::theme::INTERACTIVE_MIN_H);
                let narrow = ui.available_width() < 640.0;
                // Header click order for this frame; written back after the
                // table, like `proc_box`. MEM% and Mem share `Mem`, exactly as
                // the process table's two memory columns share `SortKey::Mem`.
                let mut sort = (sort_key, sort_desc);
                let mut groups = st.workloads.clone();
                // Sort by the name the cell draws: a container the agent
                // resolved sorts under its container name, not its id.
                view::sort_workloads_by(&mut groups, sort.0, sort.1, &|key| {
                    workload_display(key, st, loc).0
                });
                let mut tb = TableBuilder::new(ui)
                    .id_salt(("workloads-table", m.id))
                    .striped(true)
                    // CLICK, not click(): rows keep whole-row mouse clicks
                    // but leave the tab order; the named first cell is the
                    // focusable row target (A-2).
                    .sense(egui::Sense::CLICK)
                    .auto_shrink([false, true])
                    .max_scroll_height(row_h * 7.0)
                    .column(Column::remainder().at_least(120.0).clip(true))
                    .column(Column::exact(52.0))
                    .column(Column::exact(64.0))
                    .column(Column::exact(64.0));
                // Issue #106: both IO columns exist only while the connected
                // agent serves the IO rate fields (9/10, 0.5.0). A pre-IO
                // agent gets the wide layout without them instead of two
                // permanently empty columns; an unreadable version is unknown,
                // not old, and keeps them (`client::agent_lacks_io_rates`).
                let io_cols = !client::agent_lacks_io_rates(
                    st.metrics.as_ref().and_then(|m| m.agent_version.as_deref()),
                );
                if !narrow {
                    tb = tb.column(Column::exact(76.0));
                    if io_cols {
                        tb = tb.column(Column::exact(72.0));
                        tb = tb.column(Column::exact(72.0));
                    }
                }
                let out = tb
                    .header(row_h + 2.0, |mut h| {
                        let mut cols: Vec<(&str, view::WorkloadSortKey)> = vec![
                            (
                                l10n::text(loc, Key::ColWorkload),
                                view::WorkloadSortKey::Name,
                            ),
                            (l10n::text(loc, Key::ColPids), view::WorkloadSortKey::Pids),
                            (l10n::text(loc, Key::ColCpuPct), view::WorkloadSortKey::Cpu),
                            (
                                l10n::text(loc, Key::ColWorkloadRssPct),
                                view::WorkloadSortKey::Mem,
                            ),
                        ];
                        if !narrow {
                            cols.push((
                                l10n::text(loc, Key::ColWorkloadRss),
                                view::WorkloadSortKey::Mem,
                            ));
                            if io_cols {
                                cols.push((
                                    l10n::text(loc, Key::ColIoRead),
                                    view::WorkloadSortKey::IoRead,
                                ));
                                cols.push((
                                    l10n::text(loc, Key::ColIoWrite),
                                    view::WorkloadSortKey::IoWrite,
                                ));
                            }
                        }
                        let rss_hover = l10n::text(loc, Key::HoverWorkloadRss);
                        for (name, key) in &cols {
                            h.col(|ui| {
                                let on = sort.0 == *key;
                                let txt = if on {
                                    format!("{name}{}", if sort.1 { "▼" } else { "▲" })
                                } else {
                                    name.to_string()
                                };
                                // Text-only sort marker (same clickable-Label
                                // pattern as panel titles): a text glyph and the
                                // accent colour, no filled background, which is
                                // reserved for row selection and view toggles.
                                //
                                // The click is read from the allocated
                                // header row (floored to the 24px pointer
                                // minimum, A-12); the label paints inside it.
                                let (rect, resp, _child) =
                                    w::min_height_row(ui, ui.available_width());
                                w::paint_accesskit_label(ui, resp.id, rect, txt.to_string());
                                let galley = egui::WidgetText::from(
                                    RichText::new(txt).monospace().strong().color(if on {
                                        w::accent()
                                    } else {
                                        w::text()
                                    }),
                                )
                                .into_galley(
                                    ui,
                                    None,
                                    rect.width(),
                                    egui::FontId::default(),
                                );
                                ui.painter_at(rect).galley(
                                    egui::pos2(
                                        rect.left(),
                                        rect.center().y - galley.size().y / 2.0,
                                    ),
                                    galley,
                                    egui::Color32::WHITE,
                                );
                                let mut resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
                                // The two memory headers are one sort key, and
                                // the number under them is a sum, not the
                                // container's own memory: say so on hover (and
                                // in the AccessKit description, which is what a
                                // screen reader announces). The two IO headers
                                // are also a sum, and a sum over the readable
                                // rows only, so they carry their own
                                // explanation rather than the process table's.
                                if *key == view::WorkloadSortKey::Mem {
                                    resp = resp.on_hover_text(rss_hover);
                                } else if matches!(
                                    *key,
                                    view::WorkloadSortKey::IoRead | view::WorkloadSortKey::IoWrite
                                ) {
                                    resp =
                                        resp.on_hover_text(l10n::text(loc, Key::HoverWorkloadIo));
                                }
                                if resp.clicked() {
                                    sort = if on {
                                        (*key, !sort.1)
                                    } else {
                                        // Numbers default to high-first, text A-Z.
                                        (*key, default_desc_workload(*key))
                                    };
                                }
                            });
                        }
                    })
                    .body(|body| {
                        body.rows(row_h, groups.len(), |mut row| {
                            let g = &groups[row.index()];
                            let active = m.filter.as_deref() == Some(g.key.as_str());
                            let mut kb_activate = false;
                            let mut first_resp = None;
                            row.set_selected(active);
                            let mono = |s: String, c: Color32| {
                                RichText::new(s).monospace().color(if active {
                                    w::selection_text()
                                } else {
                                    c
                                })
                            };
                            let memf = g.mem_bytes as f32 * 100.0 / mem_total as f32;
                            row.col(|ui| {
                                let (label, hover) = workload_display(&g.key, st, loc);
                                let resp = ui
                                    .add(
                                        egui::Label::new(mono(
                                            label,
                                            if active { w::accent() } else { w::text() },
                                        ))
                                        .selectable(false)
                                        .sense(egui::Sense::focusable_noninteractive()),
                                    )
                                    .on_hover_text(hover);
                                first_resp = Some(resp.clone());
                                if resp.has_focus() {
                                    // Focus indicator (A-7): accent frame
                                    // inside the focused first cell.
                                    let cell = ui.max_rect();
                                    ui.painter_at(cell).rect_stroke(
                                        cell.shrink(1.0),
                                        egui::CornerRadius::ZERO,
                                        egui::Stroke::new(2.0, w::accent()),
                                        egui::StrokeKind::Inside,
                                    );
                                }
                                if resp.has_focus()
                                    && ui.input(|i| {
                                        i.key_pressed(egui::Key::Enter)
                                            || i.key_pressed(egui::Key::Space)
                                    })
                                {
                                    kb_activate = true;
                                }
                            });
                            row.col(|ui| {
                                ui.add(
                                    egui::Label::new(mono(g.pids.to_string(), w::dim()))
                                        .selectable(false),
                                );
                            });
                            row.col(|ui| {
                                w::cpu_bar_cell(
                                    ui,
                                    g.cpu_usage / 100.0,
                                    &format!("{:5.1}", g.cpu_usage),
                                );
                            });
                            row.col(|ui| {
                                ui.add(
                                    egui::Label::new(mono(
                                        format!("{memf:5.1}"),
                                        w::heat(memf / 100.0),
                                    ))
                                    .selectable(false),
                                );
                            });
                            if !narrow {
                                row.col(|ui| {
                                    ui.add(
                                        egui::Label::new(mono(view::bytes(g.mem_bytes), w::dim()))
                                            .selectable(false),
                                    );
                                });
                                if io_cols {
                                    row.col(|ui| {
                                        ui.add(
                                            egui::Label::new(mono(
                                                view::io_rate(g.io_read_bps),
                                                w::dim(),
                                            ))
                                            .selectable(false),
                                        );
                                    });
                                    row.col(|ui| {
                                        ui.add(
                                            egui::Label::new(mono(
                                                view::io_rate(g.io_write_bps),
                                                w::dim(),
                                            ))
                                            .selectable(false),
                                        );
                                    });
                                }
                            }
                            // Name the row node so a screen reader
                            // announces the workload, not "group" (A-2).
                            let row_resp = row.response();
                            let (wl_name, _) = workload_display(&g.key, st, loc);
                            let first = first_resp.expect("workload row has a first cell");
                            first.ctx.accesskit_node_builder(first.id, |node| {
                                node.set_role(egui::accesskit::Role::Row);
                                node.set_language(loc.id());
                                node.set_label(format!(
                                    "{wl_name}: {} PIDs, {:5.1}% CPU, {}",
                                    g.pids,
                                    g.cpu_usage,
                                    view::bytes(g.mem_bytes)
                                ));
                                node.set_bounds(egui::accesskit::Rect {
                                    x0: row_resp.rect.min.x.into(),
                                    y0: row_resp.rect.min.y.into(),
                                    x1: row_resp.rect.max.x.into(),
                                    y1: row_resp.rect.max.y.into(),
                                });
                                if active {
                                    node.set_selected(true);
                                }
                            });
                            if row.response().clicked() || kb_activate {
                                pick = Some(g.key.clone());
                            }
                        });
                    });
                scroll.viewport = out.inner_rect.height();
                sort_key = sort.0;
                sort_desc = sort.1;
            },
        );
        if let Some(a) = act {
            *action = Some((m.id, a));
        }
        let sort_changed = (sort_key, sort_desc) != orig_sort;
        if sort_changed || pick.is_some() {
            let toggle = pick.as_deref().map(|key| {
                if m.filter.as_deref() == Some(key) {
                    None
                } else {
                    Some(key.to_string())
                }
            });
            self.cfg.update_module(m.id, |e| {
                if sort_changed {
                    e.sort = Some(wl_sort_id(sort_key).to_string());
                    e.desc = Some(sort_desc);
                }
                if let Some(filter) = toggle.clone() {
                    e.filter = filter;
                }
            });
            self.save_cfg();
        }
        if !open != m.collapsed {
            self.set_module_collapsed(m.id, !open);
        }
        scroll
    }

    #[allow(clippy::too_many_arguments)]
    fn proc_box(
        &mut self,
        ui: &mut Ui,
        st: &State,
        max_h: f32,
        m: &store::ModuleEntry,
        keyboard_driver: bool,
        any_filter_focus: bool,
        wl_filters: &[(u64, String)],
        action: &mut Option<(u64, w::ModuleAction)>,
    ) -> LinkedTable {
        let loc = self.loc();
        let mut open = !m.collapsed;
        let mut scroll = LinkedTable::NONE;
        let title = l10n::text(loc, Key::PanelTitleProc);
        let menu = self.module_menu();
        let mut filter = m.filter.clone().unwrap_or_default();
        let (mut sort_key, mut sort_desc) = proc_sort_preset(m);
        let orig_sort = (sort_key, sort_desc);
        let mut filter_changed = false;
        let mut clear_wl: Option<u64> = None;
        let filter_id = egui::Id::unique(("proc-filter", m.id));
        let act = w::panel_module(
            ui,
            title,
            None,
            &mut open,
            egui::Id::unique(("module-header", m.id)),
            &menu,
            |ui| {
                let Some(p) = &st.procs else {
                    ui.label(RichText::new(l10n::text(loc, Key::WaitingForData)).color(w::dim()));
                    return;
                };
                // A module whose filter row and header would sit entirely below
                // the group's clip is kept in the scroll range but not painted:
                // egui still emits some fully clipped text shapes, and hidden
                // instances should neither bloat the rendered text census nor
                // look clipped. It draws as soon as it is scrolled into view.
                let body_row_h = (ui.text_style_height(&egui::TextStyle::Monospace) + 4.0)
                    .max(crate::theme::INTERACTIVE_MIN_H);
                if !keyboard_driver && ui.cursor().min.y >= ui.clip_rect().bottom() {
                    ui.allocate_space(egui::vec2(ui.available_width(), max_h + body_row_h * 4.0));
                    return;
                }
                let mem_total = st.metrics.as_ref().map(|m| m.mem_total).unwrap_or(0).max(1);
                let idx = {
                    let mut v =
                        view::select_rows_by(&p.rows, &filter, sort_key, sort_desc, &|key| {
                            workload_display(key, st, loc).0
                        });
                    // Workload-click filters: a table honours every workload
                    // instance above it whose row was clicked (the default list has
                    // the one roll-up directly above the one table).
                    if !wl_filters.is_empty() {
                        v.retain(|&i| {
                            st.row_workload
                                .get(i)
                                .is_some_and(|k| wl_filters.iter().any(|(_, w)| w == k))
                        });
                    }
                    pinned_first(&p.rows, v, self.pinned)
                };
                let slash_pressed = keyboard_driver
                    && !self.settings_open
                    && !any_filter_focus
                    && ui.input(|i| i.key_pressed(egui::Key::Slash));
                // True while any table's filter holds the keyboard, and this
                // table's own field's same-frame focus.
                let mut filter_has_focus = false;
                ui.horizontal(|ui| {
                    let r = ui
                        .add(
                            egui::TextEdit::singleline(&mut filter)
                                .id(filter_id)
                                .hint_text(l10n::text(loc, Key::FilterHint))
                                .desired_width(220.0),
                        )
                        .accessible_name(l10n::text(loc, Key::AccessFilterProcesses));
                    filter_has_focus = r.has_focus();
                    if r.changed() {
                        filter_changed = true;
                    }
                    // `/` focuses the first table's filter only when no text field
                    // holds the keyboard. The shortcut lives on the driving table;
                    // the focus test covers every table's field so typing a slash
                    // in a second table's filter never pulls focus away.
                    if slash_pressed && !filter_has_focus {
                        r.request_focus();
                    }
                    if r.has_focus() && ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                        filter.clear();
                        filter_changed = true;
                    }
                    ui.label(
                        RichText::new(l10n::fmt(
                            loc,
                            Key::CountOf,
                            &[&idx.len().to_string(), &p.rows.len().to_string()],
                        ))
                        .monospace()
                        .color(w::dim()),
                    );
                    for (wid, wk) in wl_filters {
                        // The chip names the group the way its row does: a
                        // resolved container name, not the libpod id.
                        let label = workload_display(wk, st, loc).0;
                        let chip = l10n::fmt(loc, Key::WorkloadChip, &[&label]);
                        let resp = ui
                            .add(
                                egui::Label::new(
                                    RichText::new(chip).monospace().color(w::accent()),
                                )
                                .sense(egui::Sense::click()),
                            )
                            .on_hover_text(l10n::text(loc, Key::HoverClearWorkload))
                            .on_hover_cursor(egui::CursorIcon::PointingHand);
                        if resp.clicked() {
                            clear_wl = Some(*wid);
                        }
                        // The close affordance is painted, not typed: the cross
                        // U+2715 has no glyph in the shipped faces, and a painted
                        // cross needs no glyph at all. It carries its own AccessKit
                        // name and is keyboard-operable.
                        if workload_close(ui, loc) {
                            clear_wl = Some(*wid);
                        }
                    }
                    // One named control for pinning, not a tab stop per row. Arrow
                    // keys select, P toggles the pin, and this button does the same
                    // for pointer users.
                    if let Some(pid) = self.selected
                        && let Some(r) = p.rows.iter().find(|r| r.pid == pid)
                    {
                        let next = (pid, r.start_time_ms);
                        let is_pinned = self.pinned == Some(next);
                        if ui
                            .button(l10n::text(
                                loc,
                                if is_pinned {
                                    Key::BtnUnpinProcess
                                } else {
                                    Key::BtnPinProcess
                                },
                            ))
                            .on_hover_text(l10n::text(
                                loc,
                                if is_pinned {
                                    Key::HoverUnpinProcess
                                } else {
                                    Key::HoverPinProcess
                                },
                            ))
                            .clicked()
                        {
                            self.pinned = if is_pinned { None } else { Some(next) };
                        }
                    }
                    if let Some((pid, start)) = self.pinned {
                        let gone = !p
                            .rows
                            .iter()
                            .any(|r| r.pid == pid && r.start_time_ms == start);
                        let chip = l10n::fmt(
                            loc,
                            if gone {
                                Key::PinnedGone
                            } else {
                                Key::PinnedChip
                            },
                            &[&pid.to_string()],
                        );
                        let resp = ui
                            .add(
                                egui::Label::new(RichText::new(chip).monospace().color(if gone {
                                    w::warn()
                                } else {
                                    w::accent()
                                }))
                                .sense(egui::Sense::click()),
                            )
                            .on_hover_text(l10n::text(loc, Key::HoverUnpinProcess))
                            .on_hover_cursor(egui::CursorIcon::PointingHand);
                        if resp.clicked() {
                            self.pinned = None;
                        }
                    }
                    if p.sampled_at_ms > 0 {
                        ui.label(
                            RichText::new(l10n::fmt(
                                loc,
                                Key::AtTime,
                                &[&local_time(p.sampled_at_ms)],
                            ))
                            .monospace()
                            .color(w::dim()),
                        );
                    }
                });

                let row_h = (ui.text_style_height(&egui::TextStyle::Monospace) + 4.0)
                    .max(crate::theme::INTERACTIVE_MIN_H);
                let mut sort = (sort_key, sort_desc);
                let mut selected = self.selected;
                // Esc backs out of the selection, filter focused or not (the
                // focused-filter Esc above also clears the filter text). The
                // shared-selection shortcuts run on the driving table only, so a
                // second table neither applies them twice nor competes for focus.
                if keyboard_driver
                    && !self.settings_open
                    && ui.input(|i| i.key_pressed(egui::Key::Escape))
                {
                    selected = None;
                }
                // Keyboard selection (zero-dep): Up/Down move in filtered order.
                if keyboard_driver && !self.settings_open && !idx.is_empty() {
                    let up = ui.input(|i| i.key_pressed(egui::Key::ArrowUp));
                    let down = ui.input(|i| i.key_pressed(egui::Key::ArrowDown));
                    if up || down {
                        selected = move_selection(&p.rows, &idx, selected, up);
                    }
                }
                // P pins or unpins the selected row. The pin identity includes
                // start time, so a reused pid cannot inherit it. It stays inert
                // while the filter holds the keyboard: "p" is a character a user
                // types into the filter, and a shortcut on the same key would pin
                // a row on every "p" in a process name.
                if keyboard_driver
                    && !self.settings_open
                    && !filter_has_focus
                    && !any_filter_focus
                    && ui.input(|i| i.key_pressed(egui::Key::P))
                    && let Some(pid) = selected
                    && let Some(r) = p.rows.iter().find(|r| r.pid == pid)
                {
                    let next = (pid, r.start_time_ms);
                    self.pinned = if self.pinned == Some(next) {
                        None
                    } else {
                        Some(next)
                    };
                }
                let narrow = ui.available_width() < 640.0;
                // Same gate as the workloads pane: an agent that predates the IO
                // rate fields (9/10, 0.5.0) gets no IO columns, a current agent
                // keeps them, and an unreadable version counts as unknown, not
                // old, so it keeps them and lets the em dash carry the absence.
                let io_cols = !client::agent_lacks_io_rates(
                    st.metrics.as_ref().and_then(|m| m.agent_version.as_deref()),
                );
                // Issue #143: GPU columns need a 0.6.0+ agent (per-process
                // GPU samples, field 11), a host reporting a GPU, and the
                // wide layout — the same three-way shape as `io_cols`,
                // plus the non-empty `gpus` check so a GPU-less host shows
                // no permanent dash column. An unreadable version is
                // unknown, not old, and keeps them, as with `io_cols`.
                let gpu_cols = !narrow
                    && !client::agent_lacks_gpu_procs(
                        st.metrics.as_ref().and_then(|m| m.agent_version.as_deref()),
                    )
                    && st
                        .metrics
                        .as_ref()
                        .and_then(|m| m.gpus.as_ref())
                        .is_some_and(|g| !g.is_empty());
                let mut tb = TableBuilder::new(ui)
                    .id_salt(("proc-table", m.id))
                    .striped(true)
                    // CLICK, not click(): see the workloads table (A-2).
                    .sense(egui::Sense::CLICK)
                    .auto_shrink([false, false])
                    .max_scroll_height(max_h)
                    .column(Column::exact(64.0))
                    .column(Column::remainder().at_least(110.0).clip(true));
                if !narrow {
                    tb = tb.column(Column::exact(84.0).clip(true));
                }
                tb = tb
                    .column(Column::exact(20.0))
                    .column(Column::exact(64.0))
                    .column(Column::exact(64.0));
                if !narrow {
                    tb = tb.column(Column::exact(76.0));
                    if io_cols {
                        tb = tb.column(Column::exact(72.0));
                        tb = tb.column(Column::exact(72.0));
                    }
                    if gpu_cols {
                        tb = tb.column(Column::exact(64.0));
                        tb = tb.column(Column::exact(72.0));
                    }
                    tb = tb.column(Column::exact(120.0).clip(true));
                }
                let mut cols: Vec<(&str, SortKey)> = vec![
                    (l10n::text(loc, Key::ColPid), SortKey::Pid),
                    (l10n::text(loc, Key::ColName), SortKey::Name),
                ];
                if !narrow {
                    cols.push((l10n::text(loc, Key::ColUser), SortKey::User));
                }
                cols.extend([
                    (l10n::text(loc, Key::ColState), SortKey::State),
                    (l10n::text(loc, Key::ColCpuPct), SortKey::Cpu),
                    (l10n::text(loc, Key::ColMemPct), SortKey::Mem),
                ]);
                if !narrow {
                    cols.push((l10n::text(loc, Key::ColMem), SortKey::Mem));
                    if io_cols {
                        cols.push((l10n::text(loc, Key::ColIoRead), SortKey::IoRead));
                        cols.push((l10n::text(loc, Key::ColIoWrite), SortKey::IoWrite));
                    }
                    if gpu_cols {
                        cols.push((l10n::text(loc, Key::ColGpuPct), SortKey::Gpu));
                        cols.push((l10n::text(loc, Key::ColVram), SortKey::GpuVram));
                    }
                    // Same rule as the Workloads pane: the column is a sort header
                    // now, not display only.
                    cols.push((l10n::text(loc, Key::ColWorkload), SortKey::Workload));
                }
                let out = tb
                    .header(row_h + 2.0, |mut h| {
                        for (name, key) in &cols {
                            h.col(|ui| {
                                let on = sort.0 == *key;
                                let txt = if on {
                                    format!("{name}{}", if sort.1 { "▼" } else { "▲" })
                                } else {
                                    name.to_string()
                                };
                                // Text-only sort marker (same clickable-Label pattern
                                // as panel titles): the filled Accent background is
                                // reserved for row selection and view toggles, so the
                                // three blue fills stop competing.
                                //
                                // Read the click from the allocated header row
                                // (floored to the 24px pointer minimum, A-12):
                                // the label paints inside it.
                                let (rect, resp, _child) =
                                    w::min_height_row(ui, ui.available_width());
                                w::paint_accesskit_label(ui, resp.id, rect, txt.to_string());
                                let galley = egui::WidgetText::from(
                                    RichText::new(txt).monospace().strong().color(if on {
                                        w::accent()
                                    } else {
                                        w::text()
                                    }),
                                )
                                .into_galley(
                                    ui,
                                    None,
                                    rect.width(),
                                    egui::FontId::default(),
                                );
                                ui.painter_at(rect).galley(
                                    egui::pos2(
                                        rect.left(),
                                        rect.center().y - galley.size().y / 2.0,
                                    ),
                                    galley,
                                    egui::Color32::WHITE,
                                );
                                let mut resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
                                if matches!(*key, SortKey::IoRead | SortKey::IoWrite) {
                                    resp = resp.on_hover_text(l10n::text(loc, Key::IoRateHover));
                                } else if *key == SortKey::Gpu {
                                    resp = resp.on_hover_text(l10n::text(loc, Key::GpuHover));
                                } else if *key == SortKey::GpuVram {
                                    resp = resp.on_hover_text(l10n::text(loc, Key::VramHover));
                                }
                                if resp.clicked() {
                                    sort = if on {
                                        (*key, !sort.1)
                                    } else {
                                        // Numbers default to high-first, text to A-Z.
                                        (*key, default_desc(*key))
                                    };
                                }
                            });
                        }
                    })
                    .body(|body| {
                        body.rows(row_h, idx.len(), |mut row| {
                            let r = &p.rows[idx[row.index()]];
                            let row_wk = st.row_workload.get(idx[row.index()]).map(String::as_str);
                            let sel = selected == Some(r.pid);
                            let mut kb_activate = false;
                            let mut first_resp = None;
                            row.set_selected(sel);
                            let mono = |s: String, c: Color32| {
                                RichText::new(s).monospace().color(if sel {
                                    w::selection_text()
                                } else {
                                    c
                                })
                            };
                            let memf = r.mem_bytes as f32 * 100.0 / mem_total as f32;
                            row.col(|ui| {
                                let pinned_here = self.pinned.is_some_and(|(pid, start)| {
                                    pid == r.pid && start == r.start_time_ms
                                });
                                let resp = ui.add(
                                    egui::Label::new(mono(
                                        r.pid.to_string(),
                                        if pinned_here { w::accent() } else { w::dim() },
                                    ))
                                    .selectable(false)
                                    .sense(egui::Sense::focusable_noninteractive()),
                                );
                                first_resp = Some(resp.clone());
                                if resp.has_focus() {
                                    // Focus indicator (A-7): accent frame
                                    // inside the focused first cell.
                                    let cell = ui.max_rect();
                                    ui.painter_at(cell).rect_stroke(
                                        cell.shrink(1.0),
                                        egui::CornerRadius::ZERO,
                                        egui::Stroke::new(2.0, w::accent()),
                                        egui::StrokeKind::Inside,
                                    );
                                }
                                if resp.has_focus()
                                    && ui.input(|i| {
                                        i.key_pressed(egui::Key::Enter)
                                            || i.key_pressed(egui::Key::Space)
                                    })
                                {
                                    kb_activate = true;
                                }
                            });
                            row.col(|ui| {
                                ui.add(
                                    egui::Label::new(mono(r.name.clone(), w::text()))
                                        .selectable(false),
                                );
                            });
                            if !narrow {
                                row.col(|ui| {
                                    ui.add(
                                        egui::Label::new(mono(
                                            r.user.clone(),
                                            if r.user == "root" {
                                                w::warn()
                                            } else {
                                                w::dim()
                                            },
                                        ))
                                        .selectable(false),
                                    );
                                });
                            }
                            row.col(|ui| {
                                ui.add(
                                    egui::Label::new(mono(
                                        view::state_letter(&r.state).into(),
                                        w::dim(),
                                    ))
                                    .selectable(false),
                                );
                            });
                            row.col(|ui| {
                                w::cpu_bar_cell(
                                    ui,
                                    r.cpu_usage / 100.0,
                                    &format!("{:5.1}", r.cpu_usage),
                                );
                            });
                            row.col(|ui| {
                                ui.add(
                                    egui::Label::new(mono(
                                        format!("{memf:5.1}"),
                                        w::heat(memf / 100.0),
                                    ))
                                    .selectable(false),
                                );
                            });
                            if !narrow {
                                row.col(|ui| {
                                    ui.add(
                                        egui::Label::new(mono(view::bytes(r.mem_bytes), w::dim()))
                                            .selectable(false),
                                    );
                                });
                                if io_cols {
                                    row.col(|ui| {
                                        ui.add(
                                            egui::Label::new(mono(
                                                view::io_rate(r.io_read_bps),
                                                w::dim(),
                                            ))
                                            .selectable(false),
                                        );
                                    });
                                    row.col(|ui| {
                                        ui.add(
                                            egui::Label::new(mono(
                                                view::io_rate(r.io_write_bps),
                                                w::dim(),
                                            ))
                                            .selectable(false),
                                        );
                                    });
                                }
                                if gpu_cols {
                                    // Dominant-device SM (one decimal) and
                                    // summed VRAM; `view` renders `–` when no
                                    // sample reports one (empty `gpu` vec).
                                    row.col(|ui| {
                                        ui.add(
                                            egui::Label::new(mono(
                                                view::gpu_sm_cell(&r.gpu),
                                                w::dim(),
                                            ))
                                            .selectable(false),
                                        );
                                    });
                                    row.col(|ui| {
                                        ui.add(
                                            egui::Label::new(mono(
                                                view::gpu_vram_cell(&r.gpu),
                                                w::dim(),
                                            ))
                                            .selectable(false),
                                        );
                                    });
                                }
                                row.col(|ui| {
                                    let (label, hover) =
                                        workload_display(row_wk.unwrap_or(""), st, loc);
                                    ui.add(
                                        egui::Label::new(mono(label, w::dim())).selectable(false),
                                    )
                                    .on_hover_text(hover);
                                });
                            }
                            // Name the row node like the workload rows (A-2):
                            // identity first, then the numbers the row paints.
                            let row_resp = row.response();
                            let row_display = if r.name.trim().is_empty() {
                                format!("PID {}", r.pid)
                            } else {
                                format!("{} (PID {})", r.name, r.pid)
                            };
                            let mut row_name = format!(
                                "{row_display}: {:5.1}% CPU, {:5.1}% MEM",
                                r.cpu_usage, memf
                            );
                            if let Some(wk) = row_wk {
                                let (wl_label, _) = workload_display(wk, st, loc);
                                if !wl_label.is_empty() {
                                    row_name.push_str(&format!(", {wl_label}"));
                                }
                            }
                            let first = first_resp.expect("process row has a first cell");
                            first.ctx.accesskit_node_builder(first.id, |node| {
                                node.set_role(egui::accesskit::Role::Row);
                                node.set_language(loc.id());
                                node.set_label(row_name);
                                node.set_bounds(egui::accesskit::Rect {
                                    x0: row_resp.rect.min.x.into(),
                                    y0: row_resp.rect.min.y.into(),
                                    x1: row_resp.rect.max.x.into(),
                                    y1: row_resp.rect.max.y.into(),
                                });
                                if sel {
                                    node.set_selected(true);
                                }
                            });
                            if row.response().clicked() || kb_activate {
                                selected = if selected == Some(r.pid) {
                                    None
                                } else {
                                    Some(r.pid)
                                };
                            }
                        });
                    });
                scroll.viewport = out.inner_rect.height();
                sort_key = sort.0;
                sort_desc = sort.1;
                self.selected = selected;
            },
        );
        if let Some(a) = act {
            *action = Some((m.id, a));
        }
        let sort_changed = (sort_key, sort_desc) != orig_sort;
        if filter_changed || sort_changed {
            self.cfg.update_module(m.id, |e| {
                if filter_changed {
                    e.filter = (!filter.is_empty()).then(|| filter.clone());
                }
                if sort_changed {
                    e.sort = Some(proc_sort_id(sort_key).to_string());
                    e.desc = Some(sort_desc);
                }
            });
            self.save_cfg();
        }
        if let Some(wid) = clear_wl {
            self.cfg.update_module(wid, |e| e.filter = None);
            self.save_cfg();
        }
        let collapsed = !open;
        if collapsed != m.collapsed {
            self.set_module_collapsed(m.id, collapsed);
        }
        scroll
    }

    /// Name/URL checks shared by Settings add and the onboarding test.
    /// Returns the normalized URL (`ws(s)://host:port/path` with the agent
    /// port and `/ws` assumed) so callers store and probe one value.
    fn validate_source(&self, name: &str, url: &str) -> Result<String, String> {
        let loc = self.loc();
        let name = name.trim();
        if name.is_empty() {
            return Err(l10n::text(loc, Key::NameEmpty).to_string());
        }
        if self.cfg.sources.iter().any(|s| s.name == name) {
            return Err(l10n::fmt(loc, Key::SourceExists, &[name]));
        }
        client::normalize_base_url(url).map_err(|e| l10n::fmt(loc, Key::BadUrl, &[&e.to_string()]))
    }

    /// Validate and append a source. Pure cfg mutation; the caller saves.
    /// The stored URL is the normalized form (bare hosts gain `ws://`,
    /// port 45976 and `/ws`).
    fn add_source(&mut self, name: &str, url: &str) -> Result<(), String> {
        self.add_source_with_scope(name, url, client::Scope::Full)
    }

    /// [`Self::add_source`] for a source whose credential already has a known
    /// scope (a `/pair` exchange issues read-only tokens).
    fn add_source_with_scope(
        &mut self,
        name: &str,
        url: &str,
        scope: client::Scope,
    ) -> Result<(), String> {
        let normalized = self.validate_source(name, url)?;
        self.cfg.sources.push(store::Source {
            name: name.trim().to_string(),
            url: normalized,
            scope,
            last_agent_version: None,
        });
        if self.cfg.sources.len() == 1 {
            self.cfg.active = 0;
        }
        Ok(())
    }

    /// Scope of the credential the wizard will store. The paired scope applies
    /// only while the issued token is the one that will be saved; a token the
    /// user typed replaces it and is the operator's manual (full-scope) token.
    fn onboard_scope(&self) -> client::Scope {
        match self.onboard.as_ref() {
            Some(ob) => {
                setup::saved_scope(!client::clean_token(&ob.token).is_empty(), ob.issued_scope)
            }
            None => client::Scope::Full,
        }
    }

    /// Identity of the wizard's current fields (trimmed name, normalized URL,
    /// effective token). Save is gated on a pass for exactly these values, and
    /// a running Test is keyed by them. A token issued by `/pair` stands in for
    /// the token field, so a paired host never needs its secret retyped or
    /// rendered.
    fn onboard_current(&self) -> TestedInput {
        match self.onboard.as_ref() {
            Some(ob) => TestedInput::new(&ob.name, &ob.url, &ob.effective_token()),
            None => TestedInput::default(),
        }
    }

    /// Remove a source and keep `active` valid. Pure cfg mutation; the
    /// caller saves and restarts the client.
    fn remove_source(&mut self, idx: usize) {
        if idx >= self.cfg.sources.len() {
            return;
        }
        // A removed host's green Test record must not outlive it, or a later
        // source reusing that address would inherit a Test it never ran.
        let url = self.cfg.sources[idx].url.clone();
        self.forget_probe_green(&url);
        self.cfg.sources.remove(idx);
        if self.cfg.sources.is_empty() {
            self.cfg.active = 0;
        } else if self.cfg.active >= self.cfg.sources.len() {
            self.cfg.active = self.cfg.sources.len() - 1;
        } else if idx < self.cfg.active {
            self.cfg.active -= 1;
        }
    }

    /// Token, URL field and client follow `cfg.active`. Call after any
    /// source switch, removal, or onboarding completion.
    fn use_active_source(&mut self, ctx: &egui::Context) {
        // A new selection generation: anything admitted for the previous host
        // (an in-flight push, a reply, a mirrored metric) is now stale, and
        // `start_client` re-binds the state to the host chosen here.
        self.selection_generation.fetch_add(1, Ordering::SeqCst);
        let (token, src) = match self.cfg.active_source() {
            Some(s) => store::load_token_for(&s.name),
            None => (None, TokenSource::Missing),
        };
        self.token = token;
        self.token_src = src;
        self.url_edit = self
            .cfg
            .active_source()
            .map(|s| s.url.clone())
            .unwrap_or_default();
        self.token_edit.clear();
        self.start_client(ctx);
        self.update_title(ctx);
    }

    /// Window title follows the active source.
    fn update_title(&self, ctx: &egui::Context) {
        let title = match self.cfg.active_source() {
            Some(s) => format!("EBBTOP {}", s.name),
            None => "EBBTOP".to_string(),
        };
        ctx.send_viewport_cmd(egui::ViewportCommand::Title(title));
    }

    /// One-shot connection test for a source row. The result arrives on
    /// `test_rx` and is polled in `settings()`.
    fn start_probe(&mut self, idx: usize) {
        self.ensure_rt();
        let Some(s) = self.cfg.sources.get(idx) else {
            return;
        };
        let Some(rt) = &self.rt else {
            self.source_msg = Some(l10n::text(self.loc(), Key::TestUnavailable).to_string());
            return;
        };
        let token = if idx == self.cfg.active {
            self.token.clone()
        } else {
            store::load_token_for(&s.name).0
        };
        let url = s.url.clone();
        let (tx, rx) = std::sync::mpsc::channel();
        self.test_rx = Some(rx);
        // The source this Test is for, held on the shared `Probes` record
        // rather than beside the channel, so a result is only ever recorded
        // against the URL it was probed for.
        self.source_probes.start(url.clone());
        self.testing = true;
        self.source_msg = None;
        self.source_failure = None;
        rt.spawn(async move {
            let r = client::probe_once(&url, token.as_deref(), Duration::from_secs(5)).await;
            if matches!(
                r.as_ref().map(|ok| ok.carrier),
                Ok(client::TokenCarrier::LegacyQuery)
            ) {
                // Scrubbed line only: never the token or the URL it rode in on.
                store::append_log("probe ok carrier=legacy-query");
            }
            let _ = tx.send(r.map(|ok| ok.hostname));
        });
    }

    /// Poll the Sources tab's in-flight Test. A green result records the
    /// normalized URL it was started for, so a later failed Test on another
    /// source cannot erase it; a failure clears only its own URL. Split from
    /// `settings()` so tests can drive it without a frame.
    fn poll_source_test(&mut self) {
        if !self.testing {
            return;
        }
        match self.test_rx.as_ref().and_then(|rx| rx.try_recv().ok()) {
            Some(r) => {
                self.testing = false;
                self.test_rx = None;
                // The URL this test was started for, not whatever the active
                // source is now: a switch mid-test must not mark the wrong
                // source green.
                // Settle first and honour its verdict: `None` means the Test
                // this result belongs to was abandoned, replaced or reset
                // while it was in flight, so there is no row whose state it
                // describes. Reporting it would print "connected: <old host>"
                // for an address no source holds.
                let settled = match r {
                    Ok(_) => self.source_probes.settle(ProbeResult::Passed),
                    Err(_) => self.source_probes.settle(ProbeResult::Failed),
                };
                if settled.is_none() {
                    return;
                }
                match r {
                    Ok(host) => {
                        self.source_failure = None;
                        self.source_msg = Some(l10n::fmt(self.loc(), Key::ConnectedTo, &[&host]));
                    }
                    Err(e) => {
                        let d = client::Diagnosis::from_error(&client::redact(
                            e,
                            self.token.as_deref(),
                        ));
                        store::append_log(&format!("source test {}", d.log_line()));
                        self.source_msg = None;
                        self.source_failure = Some(d);
                    }
                }
            }
            None if self.test_rx.is_none() => self.testing = false,
            None => {}
        }
    }

    /// Whether the Sources tab has connected to this normalized URL
    /// successfully this session (drives the row's green "tested" mark).
    fn is_probe_green(&self, url: &str) -> bool {
        self.source_probes.passed(url)
    }

    /// Drop a URL's green Test record. The record is keyed by the normalized
    /// URL a Test ran against, so an edited address would otherwise keep the
    /// mark for an endpoint that was never tested. Called whenever a source's
    /// URL changes or the source goes away.
    fn forget_probe_green(&mut self, url: &str) {
        // Drops the record and, in the same transition, a Test still in flight
        // for this address: a late success for a URL nobody owns any more is
        // never recorded.
        self.source_probes.abandon(url);
    }

    /// The Connection tab's credential gate, derived and never persisted
    /// (issue 39 + its comment, corrected for review finding 2). Satisfied
    /// whenever at least one source exists.
    ///
    /// The first cut gated on "the active source resolves a credential, or some
    /// source passed a `Test` this session". That read well but walled off the
    /// only path to a first credential: a host added with a blank token has no
    /// stored credential, the Connection field was disabled, and a `Test`
    /// cannot pass without a token — so the source was stuck with nothing to
    /// connect with. The gate also protected nothing: it hid the field exactly
    /// in the state where the credential exists (the only state where it can be
    /// overwritten), and showed it where there is nothing to overwrite.
    ///
    /// What it is for is the fresh install: with zero sources there is no
    /// target to save onto, and adding the first host is the Sources pane's
    /// job. So the rule is closed with zero sources and open otherwise — a
    /// source that has never had a credential needs its first one entered, and
    /// there is nothing there to lose.
    fn connection_token_gate(&self) -> bool {
        !self.cfg.sources.is_empty()
    }

    /// Wizard connection test: validates the fields, then probes once.
    /// The result arrives on the wizard's channel, polled in `onboarding()`.
    fn onboard_test(&mut self) {
        let (name, url, tok) = match self.onboard.as_ref() {
            Some(ob) => (ob.name.clone(), ob.url.clone(), ob.effective_token()),
            None => return,
        };
        let normalized = match self.validate_source(&name, &url) {
            Ok(u) => u,
            Err(e) => {
                if let Some(ob) = self.onboard.as_mut() {
                    ob.msg = Some(e);
                }
                return;
            }
        };
        if tok.is_empty() {
            let msg = l10n::text(self.loc(), Key::NoteNoCredential).to_string();
            if let Some(ob) = self.onboard.as_mut() {
                ob.msg = Some(msg);
            }
            return;
        }
        self.ensure_rt();
        let Some(rt) = &self.rt else {
            let msg = l10n::text(self.loc(), Key::TestUnavailable).to_string();
            if let Some(ob) = self.onboard.as_mut() {
                ob.msg = Some(msg);
            }
            return;
        };
        let (tx, rx) = std::sync::mpsc::channel();
        if let Some(ob) = self.onboard.as_mut() {
            ob.rx = Some(rx);
            ob.testing = true;
            ob.msg = None;
            ob.failure = None;
            // Keyed before the spawn so the result can only be recorded
            // against the fields it probed (the normalized address, which is
            // what the source row stores).
            start_onboard_probe(ob, &name, &normalized, &tok);
        }
        rt.spawn(async move {
            let r =
                client::probe_once(&normalized, Some(tok.as_str()), Duration::from_secs(5)).await;
            if matches!(
                r.as_ref().map(|ok| ok.carrier),
                Ok(client::TokenCarrier::LegacyQuery)
            ) {
                // Scrubbed line only: never the token or the URL it rode in on.
                store::append_log("probe ok carrier=legacy-query");
            }
            let _ = tx.send(r.map(|ok| ok.hostname));
        });
    }

    /// The Save gate, one definition for the button and for Save itself: a
    /// green Test of exactly these values, all of them present
    /// ([`setup::save_eligible`]).
    fn onboard_save_gate(&self) -> bool {
        let current = self.onboard_current();
        let probes = self.onboard.as_ref().map(|ob| &ob.probes);
        probes.is_some_and(|p| setup::save_eligible(&current, p))
    }

    /// Why the wizard's Save is locked while a Test did pass: the fields were
    /// edited after the green Test, so the pass no longer covers them. One
    /// definition for the note drawn beside the button.
    fn onboard_pass_is_stale(&self) -> bool {
        let current = self.onboard_current();
        match self.onboard.as_ref() {
            Some(ob) => ob.probes.has_pass() && !setup::save_eligible(&current, &ob.probes),
            None => false,
        }
    }

    /// Wizard save: requires a green Test of the exact current values, then
    /// stores the source + token and connects. A keyring failure keeps the
    /// token for this session (as in Settings) rather than blocking first run.
    fn onboard_save(&mut self, ctx: &egui::Context) {
        let loc = self.loc();
        if !self.onboard_save_gate() {
            if let Some(ob) = self.onboard.as_mut() {
                ob.msg = Some(l10n::text(loc, Key::NoteTestFirst).to_string());
            }
            return;
        }
        // The identity the green Test was recorded for: name trimmed, token
        // cleaned. It is the value saved, so Save cannot store something other
        // than what was tested.
        let (name, tok) = {
            let current = self.onboard_current();
            (current.name, current.token)
        };
        if tok.is_empty() {
            let msg = l10n::text(loc, Key::NoteNoCredential).to_string();
            if let Some(ob) = self.onboard.as_mut() {
                ob.msg = Some(msg);
            }
            return;
        }
        let url = self
            .onboard
            .as_ref()
            .map(|ob| ob.url.clone())
            .unwrap_or_default();
        let scope = self.onboard_scope();
        if let Err(e) = self.add_source_with_scope(&name, &url, scope) {
            if let Some(ob) = self.onboard.as_mut() {
                ob.msg = Some(e);
            }
            return;
        }
        self.cfg.active = self.cfg.sources.len() - 1;
        let user = self
            .cfg
            .active_source()
            .map(|s| s.name.clone())
            .unwrap_or_default();
        // The source just saved is the one the session connects to, so a
        // refused store can still keep the token for this session.
        let written = CredentialWrite::new(
            true,
            store::save_token_for(&user, &tok).map_err(|e| e.to_string()),
        );
        self.token_src = written.token_source();
        if written.reason().is_some() {
            store::append_log("onboarding: token kept for this session only");
        }
        // A paired host whose name the user changed keeps one entry: the one
        // under the name actually saved. Drop the pairing-time entry.
        if let Some(old) = self.onboard.as_ref().and_then(|ob| ob.issued_name.clone())
            && old != user
        {
            store::delete_token_for(&old);
        }
        self.token = Some(tok);
        self.url_edit = self
            .cfg
            .active_source()
            .map(|s| s.url.clone())
            .unwrap_or_default();
        let _ = store::save_config(&self.cfg);
        self.onboard = None;
        self.start_client(ctx);
        self.update_title(ctx);
    }

    /// The Sources add row's `Add`: store the source, then its credential under
    /// that name, so one pane finishes the job (issue 39). A blank token is
    /// allowed — the host is added and its first credential can be entered in
    /// the Connection tab, which is open for any existing source. The token is
    /// never rendered: it goes to the OS store and the field is cleared either
    /// way. A store refusal keeps it for this session when this source becomes
    /// the active one (the same `TokenSessionOnly` promise `save_settings()`
    /// keeps); for a source that is not active there is no session token to hold
    /// it, so the message says plainly that it was not stored (review finding 3).
    fn commit_new_source(&mut self, ctx: &egui::Context) {
        let loc = self.loc();
        let name = self.source_name_edit.trim().to_string();
        let url = self.source_url_edit.clone();
        let token = client::clean_token(&self.source_token_edit);
        if let Err(e) = self.add_source(&name, &url) {
            // The typed values stay so the user fixes one field instead of
            // retyping all three.
            self.source_msg = Some(e);
            return;
        }
        self.source_name_edit.clear();
        self.source_url_edit.clear();
        self.source_token_edit.clear();
        self.source_msg = Some(l10n::fmt(loc, Key::AddedSource, &[&name]));
        // A store refusal: remember the result, and tell the truth about what
        // was kept once the source's role is settled below.
        let written = if token.is_empty() {
            None
        } else {
            Some(store::save_token_for(&name, &token).map_err(|e| e.to_string()))
        };
        if written.as_ref().is_some_and(|w| w.is_err()) {
            store::append_log("source add: credential store refused the token");
        }
        let _ = store::save_config(&self.cfg);
        // A first source becomes active: connect to it now. A second host must
        // not bounce the client that is already live.
        if self.cfg.sources.len() == 1 {
            // `use_active_source` re-reads the (empty) store, so hand it the
            // session token afterwards — never before, or it is discarded.
            self.use_active_source(ctx);
        }
        if let Some(result) = written {
            // Whether this add owns the live session is what decides the truth
            // of the message, so it is settled here rather than at the store.
            let live = self.cfg.active_source().map(|s| s.name.as_str()) == Some(&name);
            match CredentialWrite::new(live, result) {
                CredentialWrite::Stored => {}
                CredentialWrite::Session(reason) => {
                    // Same keep-for-session contract as `save_settings()`.
                    self.token = Some(token.clone());
                    self.token_src = TokenSource::Error(reason);
                    self.start_client(ctx);
                }
                CredentialWrite::NotStored(reason) => {
                    self.source_msg = Some(l10n::fmt(loc, Key::TokenNotStored, &[&reason]));
                }
            }
        }
    }

    /// Write an issued token to the existing per-host credential store under
    /// the source name. This is the only place the token goes: never a text
    /// field, a log line or a support summary. Returns whether the store took
    /// it (a headless session can lack one; the session keeps working).
    fn store_issued_token(name: &str, token: &str) -> bool {
        match store::save_token_for(name, token) {
            Ok(()) => true,
            Err(_) => {
                store::append_log(
                    "pairing: credential store unavailable; token kept for this session only",
                );
                false
            }
        }
    }

    /// Drain the wizard's discovery scan and pairing exchange. Run before the
    /// window draws so a finished exchange is applied in the same frame.
    fn onboarding_poll(&mut self) {
        let mut outcome = None;
        if let Some(ob) = self.onboard.as_mut() {
            ob.discovery.poll();
            if let Some(p) = ob.pair.as_mut()
                && let Some(o) = p.poll()
            {
                outcome = Some((p.name.clone(), p.url.clone(), o));
            }
        }
        if let Some((name, url, out)) = outcome {
            self.onboard_paired(&name, &url, out);
        }
    }

    /// A wizard pairing exchange succeeded. The host prefills the fields and
    /// the issued token becomes the effective credential, but Save stays
    /// locked until the existing Test passes for these exact values.
    fn onboard_paired(&mut self, name: &str, url: &str, out: PairOutcome) {
        let loc = self.loc();
        let taken: Vec<String> = self.cfg.sources.iter().map(|s| s.name.clone()).collect();
        let base = if out.host.trim().is_empty() {
            name
        } else {
            out.host.as_str()
        };
        let name = ebbtop_core::pairing::unique_source_name(base, &taken);
        let stored = Self::store_issued_token(&name, &out.token);
        store::append_log(&format!("pairing ok host={name} scope={}", out.scope));
        if let Some(ob) = self.onboard.as_mut() {
            ob.pair = None;
            ob.name = name.clone();
            ob.url = url.to_string();
            // The secret lives in the credential store and in `issued`; the
            // rendered field stays empty.
            ob.token.clear();
            ob.issued = Some(out.token);
            ob.issued_name = Some(name.clone());
            ob.issued_scope = client::Scope::from_wire(&out.scope);
            // A different host: nothing this pane recorded or started belongs
            // to it, so a late result for the old host is never read at all —
            // it must not report a connection, a failure or a log line for the
            // host that is on screen now.
            ob.take_new_host();
            ob.failure = None;
            ob.msg = Some(if stored {
                l10n::fmt(loc, Key::PairedSavedOnboarding, &[&name])
            } else {
                l10n::fmt(loc, Key::PairedSessionOnlyOnboarding, &[&name])
            });
        }
    }

    /// Open the wizard's code prompt for the fields as typed, validating the
    /// name and address first so a typo never becomes a network call.
    fn onboard_begin_pair(&mut self) {
        let (name, url) = match self.onboard.as_ref() {
            Some(ob) => (ob.name.trim().to_string(), ob.url.trim().to_string()),
            None => return,
        };
        if let Err(e) = self.validate_source(&name, &url) {
            if let Some(ob) = self.onboard.as_mut() {
                ob.msg = Some(e);
            }
            return;
        }
        if let Some(ob) = self.onboard.as_mut() {
            ob.pair = Some(Pairing::for_address(&name, &url));
            ob.msg = None;
            ob.failure = None;
        }
    }

    /// Settings > Sources: a pairing exchange succeeded. Adds the source
    /// under a free name and stores the token beside it; a first source then
    /// becomes active, exactly like the wizard's save.
    fn settings_paired(&mut self, ctx: &egui::Context, url: &str, out: PairOutcome) {
        let loc = self.loc();
        let taken: Vec<String> = self.cfg.sources.iter().map(|s| s.name.clone()).collect();
        let name = ebbtop_core::pairing::unique_source_name(&out.host, &taken);
        let normalized = match self.validate_source(&name, url) {
            Ok(u) => u,
            Err(e) => {
                self.pair_new = None;
                self.pair_msg = Some(l10n::fmt(loc, Key::PairedNotAdded, &[&e]));
                return;
            }
        };
        let first = self.cfg.sources.is_empty();
        self.cfg.sources.push(store::Source {
            name: name.clone(),
            url: normalized,
            scope: client::Scope::from_wire(&out.scope),
            last_agent_version: None,
        });
        if first {
            self.cfg.active = 0;
        }
        let stored = Self::store_issued_token(&name, &out.token);
        let _ = store::save_config(&self.cfg);
        store::append_log(&format!("pairing ok host={name} scope={}", out.scope));
        self.pair_new = None;
        self.pair_msg = Some(if stored {
            l10n::fmt(loc, Key::PairedSavedSettings, &[&name])
        } else {
            l10n::fmt(loc, Key::PairedSessionOnlySettings, &[&name])
        });
        if first {
            self.use_active_source(ctx);
        }
    }

    /// Most recent classified Test failure: what a support summary reports
    /// as "last failure". Wizard first, then the Sources tab.
    fn active_failure(&self) -> Option<&client::Diagnosis> {
        self.onboard
            .as_ref()
            .and_then(|ob| ob.failure.as_ref())
            .or(self.source_failure.as_ref())
    }

    /// Connection state in one word, the same words the status bar uses.
    /// Canonical English on purpose: this feeds `support_summary_text`, which
    /// stays English/canonical in every locale (see `docs/l10n-scope.md`).
    fn connection_word(&self) -> String {
        let st = self.shared.lock().unwrap_or_else(|e| e.into_inner());
        let now = client::now_ms();
        match &st.conn {
            Conn::Connected => {
                if st.since_new_sample_ms(now).is_some_and(|a| a < STALE_MS) {
                    "LIVE"
                } else {
                    "STALE"
                }
            }
            Conn::Connecting { .. } => "CONNECTING",
            Conn::Down { .. } => "DOWN",
        }
        .to_string()
    }

    /// Narrow support summary: version, platform, endpoint shape, credential
    /// source, connection state, the last classified failure and whether the
    /// log exists. No host, address, path, token or token-bearing URL.
    fn support_summary_text(&self) -> String {
        let endpoint = self
            .cfg
            .active_source()
            .map(|s| store::endpoint_shape(&s.url))
            .unwrap_or_else(|| "none configured".to_string());
        let platform = format!("{} {}", std::env::consts::OS, std::env::consts::ARCH);
        let connection = self.connection_word();
        let facts = store::SupportFacts {
            version: version::current_version(),
            platform: &platform,
            sources: self.cfg.sources.len(),
            endpoint: &endpoint,
            token_source: &self.token_src,
            connection: &connection,
            failure: self
                .active_failure()
                .map(|d| (d.headline(), d.detail.as_str())),
            log_bytes: store::log_bytes(),
            config_ok: store::config_path().is_some_and(|p| p.exists()),
        };
        store::support_summary(&facts, self.token.as_deref())
    }

    /// Copy the support summary to the clipboard and save it beside the log.
    /// Returns the note the caller shows.
    fn support_summary_action(&self, ctx: &egui::Context) -> String {
        let loc = self.loc();
        let text = self.support_summary_text();
        ctx.copy_text(text.clone());
        match store::support_copy_path() {
            // The saved path is data: appended verbatim.
            Some(p) if store::write_support(&p, &text).is_ok() => {
                l10n::fmt(loc, Key::SupportCopiedSaved, &[&p.display().to_string()])
            }
            _ => l10n::text(loc, Key::SupportCopied).to_string(),
        }
    }

    fn onboarding(&mut self, ctx: &egui::Context) {
        let loc = self.loc();
        // Poll the in-flight probe, if any.
        if let Some(ob) = self.onboard.as_mut()
            && ob.testing
        {
            match ob.rx.as_ref().and_then(|rx| rx.try_recv().ok()) {
                Some(r) => {
                    ob.testing = false;
                    ob.rx = None;
                    // A completion whose Test was abandoned (the pane took on
                    // another host while this one was in flight) settles
                    // against nothing. Reporting it would show a connection —
                    // or a failure, and a log line — for a host the user is no
                    // longer looking at, so it is dropped here instead.
                    let result = match &r {
                        Ok(_) => ProbeResult::Passed,
                        Err(_) => ProbeResult::Failed,
                    };
                    // Recorded against the input the Test was started for, so
                    // an edit made while it ran is not covered by its result.
                    if ob.probes.settle_single(result).is_some() {
                        match r {
                            Ok(host) => {
                                ob.failure = None;
                                ob.msg = Some(l10n::fmt(loc, Key::ConnectedTo, &[&host]));
                                store::append_log("onboarding test ok");
                            }
                            Err(e) => {
                                // `probe_once` already drops the token; scrub
                                // the query form too, then classify. The log
                                // line is the scrubbed class + detail, never
                                // the token.
                                let d = client::Diagnosis::from_error(&client::redact(
                                    e,
                                    self.token.as_deref(),
                                ));
                                store::append_log(&format!("onboarding {}", d.log_line()));
                                ob.msg = None;
                                ob.failure = Some(d);
                            }
                        }
                    }
                }
                None if ob.rx.is_none() => ob.testing = false,
                None => {}
            }
        }
        // Discovery results and a finished pairing exchange land here.
        self.onboarding_poll();
        let mut open = self.onboard.is_some();
        let mut skip = false;
        let mut begin_pair = false;
        let mut pair_start = false;
        let mut pair_cancel = false;
        let mut test = false;
        let mut save = false;
        let mut open_logs = false;
        let mut copy_summary = false;
        // Fixed window id: the title is localized, and widget identity must not
        // depend on the locale (position, open state and scroll stay put when
        // the language changes).
        egui::Window::new(l10n::text(loc, Key::OnbTitle))
            .id(egui::Id::unique("onboarding-window"))
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                // Everything below assumes a wizard to draw. egui can call the
                // body of a closed window in debug-visibility mode, and `Skip`
                // clears the state mid-frame, so guard once here.
                if self.onboard.is_none() {
                    return;
                }
                ui.set_max_width(560.0);
                ui.label(l10n::text(loc, Key::OnbIntro));
                // Connection-time guidance, above both entry routes: the scan
                // and the manual fields send the same token over the same
                // plain ws:// transport, so the note names the transport once
                // and asks the reader to match their own network. The address
                // field below decides its second line (wss:// vs plain).
                let note_url = self
                    .onboard
                    .as_ref()
                    .map(|ob| ob.url.clone())
                    .unwrap_or_default();
                w::network_note(ui, loc, &note_url);
                ui.add_space(4.0);

                // (1) Discovery: find an agent on this segment, or skip it.
                let picked = self
                    .onboard
                    .as_mut()
                    .expect("wizard open")
                    .discovery
                    .draw(ui, loc);
                if let Some(i) = picked {
                    let agent = self
                        .onboard
                        .as_ref()
                        .and_then(|ob| ob.discovery.agents.get(i).cloned());
                    if let Some(a) = agent {
                        if let Some(ob) = self.onboard.as_mut() {
                            ob.pair = Some(Pairing::for_agent(&a));
                            ob.name = a.name.clone();
                            ob.url = a.url();
                            ob.msg = None;
                            ob.failure = None;
                            // A different host: it inherits neither an earlier
                            // pass nor a Test still running for the old one.
                            // The in-flight Test's channel goes with it, so its
                            // late completion is ignored rather than reported
                            // (success or failure) against this host.
                            ob.take_new_host();
                        }
                        store::append_log("discovery: agent picked");
                    }
                }

                // (2) Pairing-code step for the picked (or typed) host.
                if let Some(p) = self.onboard.as_mut().and_then(|ob| ob.pair.as_mut()) {
                    match p.draw(ui, loc) {
                        PairAction::Start => pair_start = true,
                        PairAction::Cancel => pair_cancel = true,
                        PairAction::None => {}
                    }
                }

                ui.add_space(6.0);
                ui.separator();
                ui.label(
                    RichText::new(l10n::text(loc, Key::OnbManualHeader))
                        .strong()
                        .color(w::text()),
                );
                ui.label(
                    RichText::new(l10n::text(loc, Key::OnbPortHint))
                        .small()
                        .color(w::dim()),
                );
                ui.label(
                    RichText::new(l10n::text(loc, Key::OnbFetchHint))
                        .small()
                        .color(w::dim()),
                );
                ui.label(
                    RichText::new(l10n::text(loc, Key::OnbBareHostTip))
                        .small()
                        .color(w::dim()),
                );
                ui.add_space(6.0);

                // Snapshot for the gated Save button; computed before the
                // mutable borrow of the wizard fields below.
                let current = self.onboard_current();
                let assumed = if current.url.is_empty() {
                    None
                } else {
                    Some(current.url.clone())
                };
                let tok_warn = client::token_warning(&current.token).is_some();
                // The gate and the stale note are the shared transitions'
                // answers, so the button, the note and Save cannot disagree.
                let can_save = self.onboard_save_gate();
                // A green Test for values the user has since edited: Save is
                // still locked, and the note says exactly why.
                let stale_test = self.onboard_pass_is_stale();
                {
                    let ob = self.onboard.as_mut().expect("wizard open");
                    let mut token_edited = false;
                    egui::Grid::new("onboard")
                        .num_columns(2)
                        .spacing([8.0, 6.0])
                        .show(ui, |ui| {
                            ui.label(l10n::text(loc, Key::LabelName));
                            ui.add(
                                egui::TextEdit::singleline(&mut ob.name)
                                    .desired_width(220.0)
                                    .hint_text("myserver"),
                            )
                            .accessible_name(l10n::text(loc, Key::LabelName));
                            ui.end_row();
                            ui.label(l10n::text(loc, Key::LabelUrl));
                            ui.add(
                                egui::TextEdit::singleline(&mut ob.url)
                                    .desired_width(220.0)
                                    .hint_text(l10n::text(loc, Key::HintUrlLong)),
                            )
                            .accessible_name(l10n::text(loc, Key::LabelUrl));
                            ui.end_row();
                            ui.label(l10n::text(loc, Key::LabelToken));
                            let tok = ui
                                .add(
                                    egui::TextEdit::singleline(&mut ob.token)
                                        .password(true)
                                        .desired_width(220.0)
                                        .hint_text(l10n::text(loc, Key::HintPasteToken)),
                                )
                                .accessible_name(l10n::text(loc, Key::AccessAgentToken));
                            token_edited = tok.changed();
                            ui.end_row();
                        });
                    // Typing a token releases a paired one: the field is the
                    // user's latest instruction, not a stale pairing.
                    if token_edited && ob.issued.is_some() {
                        ob.issued = None;
                        ob.issued_name = None;
                        ob.msg = Some(l10n::text(loc, Key::NoteTypedTokenOverride).to_string());
                    }
                    if ob.issued.is_some() {
                        ui.add(
                            egui::Label::new(
                                RichText::new(l10n::text(loc, Key::NotePairedCredential))
                                    .small()
                                    .color(w::ok()),
                            )
                            .wrap(),
                        );
                    }
                    if let Some(u) = assumed {
                        ui.label(
                            RichText::new(l10n::fmt(loc, Key::WillConnectTo, &[&u]))
                                .small()
                                .color(w::dim()),
                        );
                    }
                    if tok_warn {
                        // One fixed advisory from core (`token_warning`); the
                        // text shown is the localized equivalent, and English
                        // stays byte-identical to the core wording.
                        ui.label(
                            RichText::new(l10n::text(loc, Key::TokenUnusual))
                                .small()
                                .color(w::warn()),
                        );
                    }
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        if ui.button(l10n::text(loc, Key::BtnTest)).clicked() {
                            test = true;
                        }
                        let save_btn = ui.add_enabled(
                            can_save,
                            egui::Button::new(l10n::text(loc, Key::BtnSaveConnect)),
                        );
                        if save_btn.clicked() {
                            save = true;
                        }
                        if ui
                            .button(l10n::text(loc, Key::BtnUsePairingCode))
                            .on_hover_text(l10n::text(loc, Key::HoverUsePairingCode))
                            .clicked()
                        {
                            begin_pair = true;
                        }
                        if ui.button(l10n::text(loc, Key::BtnSkip)).clicked() {
                            skip = true;
                        }
                    });
                    if !can_save {
                        ui.label(
                            RichText::new(l10n::text(loc, Key::NoteSaveUnlock))
                                .small()
                                .color(w::dim()),
                        );
                    }
                    if stale_test {
                        ui.add(
                            egui::Label::new(
                                RichText::new(l10n::text(loc, Key::NoteFieldsChanged))
                                    .small()
                                    .color(w::warn()),
                            )
                            .wrap(),
                        );
                    }
                    if ob.testing {
                        ui.label(RichText::new(l10n::text(loc, Key::Testing)).color(w::dim()));
                    }
                    if let Some(m) = &ob.msg {
                        ui.add(egui::Label::new(RichText::new(m).color(w::warn())).wrap());
                    }
                    // Failed Test: the class, one concrete next action, the
                    // scrubbed detail, and the way to the logs. Same window,
                    // same style, one extra block (E4 surfaces, shared).
                    if let Some(d) = &ob.failure {
                        draw_failure(ui, loc, d);
                        if let Some(p) = store::log_path() {
                            ui.add(
                                egui::Label::new(
                                    RichText::new(l10n::fmt(
                                        loc,
                                        Key::LogLine,
                                        &[&p.display().to_string()],
                                    ))
                                    .small()
                                    .monospace()
                                    .color(w::dim()),
                                )
                                .wrap(),
                            );
                        }
                        ui.horizontal(|ui| {
                            if ui.button(l10n::text(loc, Key::BtnOpenLogs)).clicked() {
                                open_logs = true;
                            }
                            if ui
                                .button(l10n::text(loc, Key::BtnCopySupportSummary))
                                .clicked()
                            {
                                copy_summary = true;
                            }
                        });
                    }
                }
                if test {
                    self.onboard_test();
                }
                if save {
                    self.onboard_save(ctx);
                }
                if begin_pair {
                    self.onboard_begin_pair();
                }
                if pair_start && let Some(p) = self.onboard.as_mut().and_then(|ob| ob.pair.as_mut())
                {
                    p.start();
                }
                if pair_cancel && let Some(ob) = self.onboard.as_mut() {
                    ob.pair = None;
                }
                if open_logs
                    && let Err(e) = store::open_logs()
                    && let Some(ob) = self.onboard.as_mut()
                {
                    ob.msg = Some(open_logs_note(loc, e));
                }
                if copy_summary {
                    let m = self.support_summary_action(ctx);
                    if let Some(ob) = self.onboard.as_mut() {
                        ob.msg = Some(m);
                    }
                }
                if skip {
                    self.onboard = None;
                }
            });
        if !open {
            self.onboard = None;
        }
    }

    /// Open the Settings window on the active source's values. The one entry
    /// point for the status-bar button and the `⌘,`/`Ctrl+,` chord, so both
    /// leave the same state behind.
    fn open_settings(&mut self) {
        self.settings_open = true;
        self.url_edit = self
            .cfg
            .active_source()
            .map(|s| s.url.clone())
            .unwrap_or_default();
        self.settings_msg = None;
    }

    fn settings(&mut self, ctx: &egui::Context) {
        let mut open = self.settings_open;
        let mut save = false;
        // Discovery results and a finished pairing exchange land here, the
        // same way the wizard handles them.
        self.pair_discovery.poll();
        let mut paired = None;
        if let Some(p) = self.pair_new.as_mut()
            && let Some(o) = p.poll()
        {
            paired = Some((p.url.clone(), o));
        }
        if let Some((url, out)) = paired {
            self.settings_paired(ctx, &url, out);
        }
        // Poll the in-flight connection test, if any.
        self.poll_source_test();
        let loc = self.loc();
        egui::Window::new(l10n::text(loc, Key::SettingsTitle))
            .id(egui::Id::unique("settings-window"))
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                // A-3's class, for the Settings window: egui does not move
                // focus into a window it opens, so Tab used to walk the status
                // bar and every pane before reaching the window (10 presses).
                // Focus the first control once, on the opening frame only.
                let entering = !self.settings_was_open;
                let screen_w = ui.ctx().content_rect().width();
                let tabs: Vec<(SettingsTab, &str)> = vec![
                    (SettingsTab::Sources, l10n::text(loc, Key::TabSources)),
                    (SettingsTab::Display, l10n::text(loc, Key::TabDisplay)),
                    (SettingsTab::Modules, l10n::text(loc, Key::TabModules)),
                    (SettingsTab::Theme, l10n::text(loc, Key::TabTheme)),
                    (SettingsTab::Connection, l10n::text(loc, Key::TabConnection)),
                    #[cfg(not(feature = "store"))]
                    (SettingsTab::Updates, l10n::text(loc, Key::TabUpdates)),
                ];
                let current = self.settings_tab;
                let mut picked: Option<SettingsTab> = None;
                let mut row = |ui: &mut Ui| {
                    for (tab, label) in &tabs {
                        let r = ui.selectable_label(current == *tab, *label);
                        // Focus the active tab on the frame the window opens, so
                        // the window's own controls are the first stop instead of
                        // the status bar behind it (A-3's class, WCAG 2.4.3).
                        if entering && current == *tab {
                            r.request_focus();
                        }
                        if r.clicked() {
                            picked = Some(*tab);
                        }
                    }
                };
                // Six tab labels fit one line at 520 pt (measured: all six
                // share one row) and take two rows at 200% zoom in a 480x420
                // window, where the content cap shrinks to ~240 pt. The
                // threshold is re-derived for the sixth tab by
                // `settings_tab_row_fits_six_labels_at_the_threshold`, not
                // inherited from the five-tab value.
                if screen_w >= 520.0 {
                    ui.horizontal(&mut row);
                } else {
                    ui.horizontal_wrapped(&mut row);
                }
                if let Some(tab) = picked {
                    self.settings_tab = tab;
                }
                ui.separator();
                // The Settings content is capped at 620 pt, and narrower than
                // that when the window itself is smaller (480x420, or 200%
                // zoom on the same window): a pane that insisted on 620 hung off
                // both edges of a small window, where its left column was not
                // reachable at all.
                ui.set_max_width(SETTINGS_WIDTH.min(screen_w - 32.0).max(240.0));
                match self.settings_tab {
                    SettingsTab::Sources => self.settings_sources(ctx, ui),
                    SettingsTab::Display => self.settings_display(ui),
                    // The Modules pane lists every instance with four action
                    // buttons, so it can outgrow a short window: its body
                    // scrolls inside a height capped to the window, minus the
                    // title and tab row, exactly like the Theme pane.
                    SettingsTab::Modules => {
                        let max_h = (ui.ctx().content_rect().height() - 140.0).max(120.0);
                        egui::ScrollArea::vertical()
                            .id_salt("settings-modules-scroll")
                            .max_height(max_h)
                            .show(ui, |ui| self.settings_modules(ui));
                    }
                    // The Theme pane is the tallest tab (three schemes, user
                    // files, folder path and two notes). In a 480x420 window it
                    // ran past the bottom edge, so its body scrolls inside a
                    // height capped to the window, minus the title and tab row.
                    SettingsTab::Theme => {
                        let max_h = (ui.ctx().content_rect().height() - 140.0).max(120.0);
                        egui::ScrollArea::vertical()
                            .id_salt("settings-theme-scroll")
                            .max_height(max_h)
                            .show(ui, |ui| self.settings_theme(ui));
                    }
                    SettingsTab::Connection => {
                        if self.settings_connection(ui) {
                            save = true;
                        }
                    }
                    #[cfg(not(feature = "store"))]
                    SettingsTab::Updates => self.settings_updates(ui),
                }
            });
        if save {
            self.save_settings(ctx);
            if self.settings_msg.is_none() {
                open = false;
            }
        }
        self.settings_open = open;
        self.settings_was_open = open;
    }

    /// Reload the theme list from `dir` (the `themes` folder beside
    /// `config.json`) and make the configured theme active. A file that fails
    /// to parse lands in `theme_errors` and never reaches the palette: the
    /// active theme keeps its last good colours if its own file broke, and a
    /// stored id with no usable theme (at launch) falls back to the default.
    /// Never a half-applied theme, never a crash.
    fn reload_themes(&mut self, dir: Option<std::path::PathBuf>) {
        let (mut themes, errors) = crate::theme::load_dir(dir.as_deref());
        // A refused file must not take the active theme away. When the theme
        // in use came from a user file and that same file is now refused (a
        // half-saved edit, a typo), keep its last good palette in the list so
        // the app stays on it, instead of falling back to the default or to the
        // built-in it shadowed. At launch there is no previous theme, so a
        // broken file there still lands on the default.
        let prev = self
            .themes
            .iter()
            .find(|t| t.id == self.cfg.theme && t.user_file.is_some())
            .cloned();
        if let Some(prev) = prev {
            let file = prev
                .user_file
                .as_ref()
                .and_then(|p| p.file_name())
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            if errors.iter().any(|e| e.file == file) {
                themes.retain(|t| t.id != prev.id);
                themes.push(prev);
            }
        }
        self.themes = themes;
        self.theme_errors = errors;
        let idx = crate::theme::resolve(&self.themes, &self.cfg.theme);
        crate::theme::set_active(self.themes[idx].palette, self.themes[idx].light_base);
    }

    /// The pane's Reload: re-read the folder, then rebuild the egui `Visuals`
    /// from the (possibly edited) active theme. Without the restyle an edit to
    /// the active file reached the accessor colours but not the window fill,
    /// stripes or selection, leaving a half-applied palette.
    fn reload_and_restyle(&mut self, ctx: &egui::Context, dir: Option<std::path::PathBuf>) {
        self.reload_themes(dir);
        let idx = crate::theme::resolve(&self.themes, &self.cfg.theme);
        apply_style(ctx, &self.themes[idx].palette, self.cfg.compact);
        ctx.request_repaint();
    }

    /// Make theme `i` the active one: repalette this thread, rebuild the egui
    /// `Visuals` (so the next frame paints in it), persist the id. Only the id
    /// is stored — a theme's colours never enter `config.json`.
    fn apply_theme(&mut self, ctx: &egui::Context, i: usize) {
        let Some(t) = self.themes.get(i) else {
            return;
        };
        self.cfg.theme = t.id.clone();
        crate::theme::set_active_theme(t);
        apply_style(ctx, &t.palette, self.cfg.compact);
        let _ = store::save_config(&self.cfg);
        ctx.request_repaint();
    }

    /// Theme pane: built-ins and user files, applied on pick; the folder the
    /// files live in, a reload, and a worked example of the schema. User
    /// themes are not contrast-checked, and the pane says so.
    fn settings_theme(&mut self, ui: &mut Ui) {
        let loc = self.loc();
        ui.add(
            egui::Label::new(
                RichText::new(l10n::text(loc, Key::ThemeIntro))
                    .small()
                    .color(w::dim()),
            )
            .wrap(),
        );
        let active = crate::theme::resolve(&self.themes, &self.cfg.theme);
        let mut pick = None;
        for (i, t) in self.themes.iter().enumerate() {
            let label = match t.key_name() {
                Some(k) => l10n::text(loc, k).to_string(),
                None => t.literal_name().unwrap_or(&t.id).to_string(),
            };
            // A user file that shadows a built-in keeps the built-in's place in
            // the list; the row says so on hover, and the rule is stated below.
            let row = ui.selectable_label(i == active, label);
            let row = if t.shadows_builtin {
                row.on_hover_text(l10n::text(loc, Key::ThemeShadowRule))
            } else {
                row
            };
            if row.clicked() {
                pick = Some(i);
            }
        }
        if let Some(i) = pick {
            self.apply_theme(ui.ctx(), i);
        }

        ui.add_space(6.0);
        ui.separator();
        let dir = store::themes_dir();
        // Wrapped row: at 480x420 the pane is 240 pt wide at 200% zoom, so the
        // three controls have to be able to fall onto a second line.
        ui.horizontal_wrapped(|ui| {
            if ui
                .button(l10n::text(loc, Key::BtnOpenThemeFolder))
                .on_hover_text(
                    dir.as_deref()
                        .map(|d| d.display().to_string())
                        .unwrap_or_default(),
                )
                .clicked()
            {
                self.theme_msg = match dir.as_deref().map(store::open_folder) {
                    Some(Ok(())) => None,
                    Some(Err(e)) => Some(l10n::fmt(loc, Key::ThemeFolderFailed, &[&e.to_string()])),
                    None => Some(l10n::fmt(
                        loc,
                        Key::ThemeFolderFailed,
                        &[l10n::text(loc, Key::LogsNoDataDir)],
                    )),
                };
            }
            if ui.button(l10n::text(loc, Key::BtnReloadThemes)).clicked() {
                self.reload_and_restyle(ui.ctx(), dir.clone());
                let n = self.themes.iter().filter(|t| t.user_file.is_some()).count();
                self.theme_msg = Some(l10n::fmt(loc, Key::ThemeReloaded, &[&n.to_string()]));
            }
            if ui.button(l10n::text(loc, Key::BtnSaveThemeFile)).clicked()
                && let (Some(d), Some(t)) = (dir.as_deref(), self.themes.get(active))
            {
                self.theme_msg = Some(match crate::theme::write_file(d, &t.id, &t.palette) {
                    Ok(path) => l10n::fmt(loc, Key::ThemeSaved, &[&path.display().to_string()]),
                    Err(e) => l10n::fmt(loc, Key::ThemeFolderFailed, &[&e.to_string()]),
                });
            }
        });
        if let Some(d) = &dir {
            ui.add(
                egui::Label::new(
                    RichText::new(l10n::fmt(
                        loc,
                        Key::ThemeFolderHint,
                        &[&d.display().to_string()],
                    ))
                    .small()
                    .monospace()
                    .color(w::dim()),
                )
                .wrap(),
            );
        }
        ui.add(
            egui::Label::new(
                RichText::new(l10n::text(loc, Key::ThemeUserNote))
                    .small()
                    .color(w::warn()),
            )
            .wrap(),
        );
        ui.add(
            egui::Label::new(
                RichText::new(l10n::text(loc, Key::ThemeShadowRule))
                    .small()
                    .color(w::dim()),
            )
            .wrap(),
        );
        for e in &self.theme_errors {
            ui.add(
                egui::Label::new(
                    RichText::new(l10n::fmt(
                        loc,
                        Key::ThemeFileError,
                        &[&e.file, e.problem.as_str()],
                    ))
                    .small()
                    .color(w::bad()),
                )
                .wrap(),
            );
        }
        if let Some(m) = &self.theme_msg {
            ui.add(egui::Label::new(RichText::new(m).small().color(w::dim())).wrap());
        }
    }

    fn settings_sources(&mut self, ctx: &egui::Context, ui: &mut Ui) {
        let loc = self.loc();
        if self.cfg.sources.is_empty() {
            ui.label(RichText::new(l10n::text(loc, Key::NoSourcesAddBelow)).color(w::dim()));
        }
        let n = self.cfg.sources.len();
        for i in 0..n {
            let (name, url, is_active) = {
                let s = &self.cfg.sources[i];
                (s.name.clone(), s.url.clone(), i == self.cfg.active)
            };
            // Removal shrinks `sources` mid-loop; stop after one so the
            // fixed range never indexes past the end.
            let mut removed = false;
            // Issue 17: the configured host's agent build belongs on the
            // source entry itself, from the live frame — no discovery scan.
            // Only the active source has a connection, so only it can carry
            // a version; an inactive row stays bare rather than claiming
            // "unknown", which would read as an agent that reports nothing.
            let agent_label = if is_active {
                Some(
                    version::agent_version_label(self.agent_version_seen.as_deref())
                        .unwrap_or_else(|| l10n::text(loc, Key::AgentVersionUnknown).to_string()),
                )
            } else {
                None
            };
            ui.horizontal(|ui| {
                if ui
                    .selectable_label(is_active, &name)
                    .on_hover_text(l10n::text(loc, Key::HoverSetActiveSource))
                    .clicked()
                    && !is_active
                {
                    self.cfg.active = i;
                    let _ = store::save_config(&self.cfg);
                    self.use_active_source(ctx);
                }
                ui.label(RichText::new(&url).monospace().small().color(w::dim()));
                if let Some(label) = agent_label {
                    ui.label(RichText::new(label).small().monospace().color(w::dim()))
                        .on_hover_text(l10n::text(loc, Key::LabelAgentVersion));
                }
                // A green Test this session is a per-source fact, so the row
                // that passed says so (the shared source_msg could not show
                // which source it was about).
                if self.is_probe_green(&url) {
                    ui.label(
                        RichText::new(l10n::text(loc, Key::TestPassed))
                            .small()
                            .color(w::ok()),
                    );
                }
                if ui
                    .button(l10n::text(loc, Key::BtnTest))
                    .on_hover_text(l10n::fmt(loc, Key::HoverConnectOnce, &[&name]))
                    .clicked()
                {
                    self.start_probe(i);
                }
                if ui.button(l10n::text(loc, Key::BtnRemove)).clicked() {
                    self.remove_source(i);
                    store::delete_token_for(&name);
                    let _ = store::save_config(&self.cfg);
                    self.use_active_source(ctx);
                    removed = true;
                }
            });
            if removed {
                break;
            }
        }
        if self.testing {
            ui.label(RichText::new(l10n::text(loc, Key::Testing)).color(w::dim()));
        }
        if let Some(m) = &self.source_msg {
            ui.label(RichText::new(m).color(w::warn()));
        }
        let mut open_logs = false;
        if let Some(d) = &self.source_failure {
            draw_failure(ui, loc, d);
            if ui.button(l10n::text(loc, Key::BtnOpenLogs)).clicked() {
                open_logs = true;
            }
        }
        if open_logs && let Err(e) = store::open_logs() {
            self.source_msg = Some(open_logs_note(loc, e));
        }
        ui.separator();
        // Two rows, not one: Name + URL + Add already fill the 620 px content
        // width, so the token gets its own row under them (issue 39). Enter in
        // the token field submits, so a keyboard user who pastes a token does
        // not have to walk back up to `Add`.
        let mut add_now = false;
        ui.horizontal(|ui| {
            ui.label(l10n::text(loc, Key::LabelName));
            ui.add(
                egui::TextEdit::singleline(&mut self.source_name_edit)
                    .desired_width(110.0)
                    .hint_text(l10n::text(loc, Key::HintServerName)),
            )
            .accessible_name(l10n::text(loc, Key::AccessNewSourceName));
            ui.label(l10n::text(loc, Key::LabelUrl));
            ui.add(
                egui::TextEdit::singleline(&mut self.source_url_edit)
                    .desired_width(220.0)
                    .hint_text(l10n::text(loc, Key::HintUrlShort)),
            )
            .accessible_name(l10n::text(loc, Key::AccessNewSourceUrl));
            if ui.button(l10n::text(loc, Key::BtnAdd)).clicked() {
                add_now = true;
            }
        });
        ui.horizontal(|ui| {
            ui.label(l10n::text(loc, Key::LabelToken));
            let tok = ui
                .add(
                    egui::TextEdit::singleline(&mut self.source_token_edit)
                        .password(true)
                        .desired_width(220.0)
                        .hint_text(l10n::text(loc, Key::HintAddToken)),
                )
                .accessible_name(l10n::text(loc, Key::AccessNewSourceToken));
            if tok.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                add_now = true;
            }
            // Advisory only, and unchanged from the wizard's: an unusual shape
            // never blocks the add (old and test tokens still connect).
            if client::token_warning(&client::clean_token(&self.source_token_edit)).is_some() {
                ui.label(
                    RichText::new(l10n::text(loc, Key::TokenUnusual))
                        .small()
                        .color(w::warn()),
                );
            }
        });
        // Connection-time guidance for the manual-token path, drawn beside
        // the address it describes (the add row's URL field). The pairing
        // block below carries its own copy beside its own address, so a
        // reader never has to scroll to a different pane to learn what the
        // transport protects.
        w::network_note(ui, loc, &self.source_url_edit);
        if add_now {
            self.commit_new_source(ctx);
        }

        // ---- Pair a new host (the wizard's flow, from Settings) ----------
        ui.add_space(6.0);
        ui.separator();
        ui.label(
            RichText::new(l10n::text(loc, Key::PairNewHost))
                .strong()
                .color(w::text()),
        );
        ui.add(
            egui::Label::new(
                RichText::new(l10n::text(loc, Key::PairRunHint))
                    .small()
                    .color(w::dim()),
            )
            .wrap(),
        );
        let picked = self.pair_discovery.draw(ui, loc);
        if let Some(i) = picked {
            let agent = self.pair_discovery.agents.get(i).cloned();
            if let Some(a) = agent {
                self.pair_new = Some(Pairing::for_agent(&a));
                self.pair_msg = None;
            }
        }
        let mut manual_pair = false;
        ui.horizontal(|ui| {
            ui.label(l10n::text(loc, Key::LabelAddress));
            ui.add(
                egui::TextEdit::singleline(&mut self.pair_addr_edit)
                    .desired_width(220.0)
                    .hint_text(l10n::text(loc, Key::HintHostOrWs)),
            )
            .accessible_name(l10n::text(loc, Key::AccessAddressToPair));
            if ui
                .button(l10n::text(loc, Key::BtnPairWithCode))
                .on_hover_text(l10n::text(loc, Key::HoverPairWithCode))
                .clicked()
            {
                manual_pair = true;
            }
        });
        // Guidance for the pairing path, directly under the address field it
        // describes — the same placement the manual add row above uses, so the
        // note sits beside its own field instead of stacking into the block of
        // notes ahead of the scan controls.
        w::network_note(ui, loc, &self.pair_addr_edit);
        let mut pair_start = false;
        let mut pair_cancel = false;
        if let Some(p) = self.pair_new.as_mut() {
            match p.draw(ui, loc) {
                PairAction::Start => pair_start = true,
                PairAction::Cancel => pair_cancel = true,
                PairAction::None => {}
            }
        }
        if let Some(m) = &self.pair_msg {
            ui.add(egui::Label::new(RichText::new(m).color(w::warn())).wrap());
        }
        if manual_pair {
            let name = self.source_name_edit.trim().to_string();
            let url = self.pair_addr_edit.trim().to_string();
            match client::normalize_base_url(&url) {
                Ok(_) => {
                    self.pair_new = Some(Pairing::for_address(
                        if name.is_empty() { "host" } else { &name },
                        &url,
                    ));
                    self.pair_msg = None;
                }
                Err(e) => self.pair_msg = Some(l10n::fmt(loc, Key::BadUrl, &[&e.to_string()])),
            }
        }
        if pair_start && let Some(p) = self.pair_new.as_mut() {
            p.start();
        }
        if pair_cancel {
            self.pair_new = None;
        }
    }

    /// Settings → Modules: the dashboard's module list, in order, with the
    /// controls that manage it (add, move, switch column, remove, reset, and
    /// the layout choice). Every action writes the config once.
    fn settings_modules(&mut self, ui: &mut Ui) {
        let loc = self.loc();
        // Collected during the draw and applied once afterwards: the list is a
        // snapshot, so it is never mutated while it is being iterated.
        let mut edit: Option<ModuleEdit> = None;
        // This pane is a dense list of rows; a tighter vertical rhythm keeps
        // all eight default modules visible in the 960x1040 pane without
        // hiding rows below the fold.
        ui.spacing_mut().item_spacing.y = 0.0;
        // The heading and the layout choice share one line: layout is the one
        // setting that applies to the whole zone.
        ui.horizontal_wrapped(|ui| {
            ui.label(
                RichText::new(l10n::text(loc, Key::PanelsHeader))
                    .strong()
                    .color(w::text()),
            );
            ui.add_space(8.0);
            ui.label(RichText::new(l10n::text(loc, Key::ModuleLayout)).color(w::dim()));
            for layout in store::ModuleLayout::ALL {
                let selected = self.cfg.resolved_module_layout() == layout;
                let key = match layout {
                    store::ModuleLayout::Paired => Key::ModuleLayoutPaired,
                    store::ModuleLayout::Stacked => Key::ModuleLayoutStacked,
                };
                if ui
                    .selectable_label(selected, l10n::text(loc, key))
                    .clicked()
                {
                    self.cfg.module_layout = layout.id().to_string();
                    self.save_cfg();
                }
            }
        });
        // The pane's primary actions sit above the list, so Add and Reset stay
        // on screen at 480x420 (and at 200% zoom) where only part of the list
        // fits and the rest scrolls. The reset explanation rides the button as
        // hover text (and its AccessKit description), so the eight-module list
        // still fits a 960x1040 window without dropping rows below the fold.
        ui.horizontal_wrapped(|ui| {
            ui.menu_button(l10n::text(loc, Key::ModuleAdd), |ui| {
                for kind in store::ModuleKind::ALL {
                    if ui.button(module_name(loc, kind)).clicked() {
                        edit = Some(ModuleEdit::Add(kind));
                        ui.close();
                    }
                }
            });
            if ui
                .button(l10n::text(loc, Key::ModuleReset))
                .on_hover_text(l10n::text(loc, Key::ModuleResetNote))
                .clicked()
            {
                edit = Some(ModuleEdit::Reset);
            }
        });
        // CPU and memory take no target; one line says so, and says why a move
        // stays inside its group: zone is a property of the kind, not of the
        // arrangement. Each group's heading shares its first row's line so all
        // eight default modules stay above the fold at 960x1040.
        ui.label(
            RichText::new(format!(
                "{} {}",
                l10n::text(loc, Key::ModuleNoTarget),
                l10n::text(loc, Key::ModuleZoneNote)
            ))
            .small()
            .color(w::dim()),
        );
        let modules = self.cfg.module_list();
        let paired = self.cfg.resolved_module_layout() == store::ModuleLayout::Paired;
        if modules.is_empty() {
            ui.label(RichText::new(l10n::text(loc, Key::WaitingForData)).color(w::dim()));
        }
        for (zone, heading) in [
            (store::ModuleZone::Resource, Key::ModuleGroupResource),
            (store::ModuleZone::Process, Key::ModuleGroupProcess),
        ] {
            let group: Vec<&store::ModuleEntry> =
                modules.iter().filter(|m| m.kind.zone() == zone).collect();
            if group.is_empty() {
                ui.label(
                    RichText::new(l10n::text(loc, heading))
                        .strong()
                        .color(w::text()),
                );
            }
            for (gi, m) in group.iter().enumerate() {
                // Which buttons can act: a resource instance in the paired
                // layout moves within its own column; everything else moves
                // within its zone's list. An edge button is disabled, never a
                // no-op that looks broken.
                let (first, last) = if zone == store::ModuleZone::Resource && paired {
                    let column: Vec<&&store::ModuleEntry> =
                        group.iter().filter(|e| e.column == m.column).collect();
                    let slot = column.iter().position(|e| e.id == m.id).unwrap_or(0);
                    (slot == 0, slot + 1 == column.len())
                } else {
                    (gi == 0, gi + 1 == group.len())
                };
                // One row per instance: name, column (resource kinds only),
                // target, then its actions. Wrapped, so a narrow (or 200 % zoom)
                // pane stacks them instead of clipping.
                ui.horizontal_wrapped(|ui| {
                    if gi == 0 {
                        ui.label(
                            RichText::new(l10n::text(loc, heading))
                                .strong()
                                .color(w::text()),
                        );
                        ui.add_space(6.0);
                    }
                    ui.label(
                        RichText::new(format!("{}. {}", gi + 1, module_name(loc, m.kind)))
                            .monospace()
                            .strong()
                            .color(w::text()),
                    );
                    if zone == store::ModuleZone::Resource {
                        ui.label(
                            RichText::new(if m.column == 0 {
                                l10n::text(loc, Key::ModuleColumnLeft)
                            } else {
                                l10n::text(loc, Key::ModuleColumnRight)
                            })
                            .monospace()
                            .color(w::dim()),
                        );
                    }
                    if m.kind.takes_target() {
                        // A text field, not a picker: this pane draws without
                        // the live state, and the dashboard headers carry the
                        // pickers. A target the host does not report shows the
                        // module's note rather than silently falling back.
                        let mut text = m.target.clone().unwrap_or_default();
                        ui.label(RichText::new(l10n::text(loc, Key::ModuleTarget)).color(w::dim()));
                        let field = ui
                            .add(
                                egui::TextEdit::singleline(&mut text)
                                    .hint_text(l10n::text(loc, Key::DiskAuto))
                                    .desired_width(110.0),
                            )
                            .accessible_name(l10n::text(loc, Key::ModuleTarget));
                        if field.changed() {
                            let t = text.trim().to_string();
                            edit = Some(ModuleEdit::Target(m.id, (!t.is_empty()).then_some(t)));
                        }
                    }
                    if ui
                        .add_enabled(
                            !first,
                            egui::Button::new(l10n::text(loc, Key::ModuleMoveUp)),
                        )
                        .clicked()
                    {
                        edit = Some(ModuleEdit::Move(m.id, -1));
                    }
                    if ui
                        .add_enabled(
                            !last,
                            egui::Button::new(l10n::text(loc, Key::ModuleMoveDown)),
                        )
                        .clicked()
                    {
                        edit = Some(ModuleEdit::Move(m.id, 1));
                    }
                    if zone == store::ModuleZone::Resource {
                        let other = if m.column == 0 {
                            Key::ModuleColumnRight
                        } else {
                            Key::ModuleColumnLeft
                        };
                        if ui
                            .add_enabled(paired, egui::Button::new(l10n::text(loc, other)))
                            .on_hover_text(l10n::text(loc, Key::ModuleOtherColumn))
                            .clicked()
                        {
                            edit = Some(ModuleEdit::Column(m.id, 1u8 - m.column.min(1)));
                        }
                    }
                    if ui.button(l10n::text(loc, Key::BtnRemove)).clicked() {
                        edit = Some(ModuleEdit::Remove(m.id));
                    }
                });
            }
        }
        match edit {
            Some(ModuleEdit::Move(id, dir)) => {
                self.cfg.move_module(id, dir, paired);
                self.save_cfg();
            }
            Some(ModuleEdit::Column(id, col)) => {
                self.cfg.set_module_column(id, col);
                self.save_cfg();
            }
            Some(ModuleEdit::Remove(id)) => {
                self.cfg.remove_module(id);
                self.save_cfg();
            }
            Some(ModuleEdit::Target(id, t)) => self.set_module_target(id, t),
            Some(ModuleEdit::Add(kind)) => {
                self.cfg.add_module(kind);
                self.save_cfg();
            }
            Some(ModuleEdit::Reset) => {
                self.cfg.reset_modules();
                self.save_cfg();
            }
            None => {}
        }
    }

    fn settings_display(&mut self, ui: &mut Ui) {
        let loc = self.loc();
        // The panel visibility grid moved to the Modules pane: a checkbox
        // cannot express duplicates, order or targets, and unticking one would
        // remove every instance of that kind. This pane keeps the settings that
        // still apply to the whole dashboard.
        let top_height = ui
            .add(
                egui::Slider::new(&mut self.cfg.top_frac, 0.25..=0.75)
                    .text(l10n::text(loc, Key::TopHeight)),
            )
            .accessible_name(l10n::text(loc, Key::TopHeight));
        if top_height.changed() {
            let _ = store::save_config(&self.cfg);
        }
        ui.separator();
        ui.horizontal(|ui| {
            if ui
                .selectable_label(self.cfg.compact, l10n::text(loc, Key::Dense))
                .on_hover_text(l10n::text(loc, Key::HoverDense))
                .clicked()
            {
                self.cfg.compact = !self.cfg.compact;
                let _ = store::save_config(&self.cfg);
                style_with(ui.ctx(), self.cfg.compact);
            }
            for (s, l) in [(300u32, "5m"), (60, "60s")] {
                if ui.selectable_label(self.cfg.window_s == s, l).clicked()
                    && self.cfg.window_s != s
                {
                    self.cfg.window_s = s;
                    let _ = store::save_config(&self.cfg);
                }
            }
            if ui
                .checkbox(&mut self.cfg.log_scale, l10n::text(loc, Key::LogScale))
                .changed()
            {
                let _ = store::save_config(&self.cfg);
            }
        });
        ui.separator();
        // Language: each option is named in its own language, never translated,
        // so a user who cannot read the current UI language can still find it.
        // A pick is persisted through the same atomic config save as every
        // other display setting; the next frame repaints in the new language.
        ui.horizontal(|ui| {
            ui.label(
                RichText::new(l10n::text(loc, Key::LanguageLabel))
                    .strong()
                    .color(w::text()),
            );
            let mut chosen = None;
            for opt in Locale::ALL {
                let picked = ui
                    .selectable_label(self.cfg.locale() == opt, opt.native_name())
                    .on_hover_text(l10n::text(loc, Key::LanguageHover))
                    .clicked();
                if picked && self.cfg.locale() != opt {
                    chosen = Some(opt);
                }
            }
            if let Some(opt) = chosen {
                self.set_language(opt);
            }
            // The license notice is its own window, opened here: it rides on
            // the language row so the tab's height (and every pane behind it)
            // stays exactly as it was, and the button sits next to the fonts it
            // credits.
            if ui
                .button(l10n::text(loc, Key::NoticeTitle))
                .on_hover_text(l10n::text(loc, Key::NoticeHeading))
                .clicked()
            {
                self.font_notice_open = true;
            }
        });
    }

    /// The bundled fonts' provenance, copyright and the *exact* checked-in OFL
    /// text, readable offline from the executable (the text is compiled in with
    /// `include_str!`, so no package file beside the binary is needed). Opened
    /// from Settings > Display; it is its own window so the tab keeps its size
    /// and the 92-line license gets a real reading column.
    fn font_notice(&mut self, ctx: &egui::Context) {
        if !self.font_notice_open {
            return;
        }
        let loc = self.loc();
        let mut open = true;
        // Fixed id: the title is localized, and window identity must not depend
        // on the locale.
        egui::Window::new(l10n::text(loc, Key::NoticeTitle))
            .id(egui::Id::unique("font-notice-window"))
            .open(&mut open)
            .collapsible(false)
            .resizable(true)
            .default_width(560.0)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                ui.set_max_width(560.0);
                ui.label(
                    RichText::new(l10n::text(loc, Key::NoticeHeading))
                        .strong()
                        .color(w::text()),
                );
                ui.add(
                    egui::Label::new(
                        RichText::new(l10n::text(loc, Key::NoticeIntro))
                            .small()
                            .color(w::dim()),
                    )
                    .wrap(),
                );
                for key in [Key::NoticeFontSc, Key::NoticeFontTc] {
                    ui.add(
                        egui::Label::new(
                            RichText::new(l10n::text(loc, key))
                                .small()
                                .monospace()
                                .color(w::dim()),
                        )
                        .wrap(),
                    );
                }
                ui.separator();
                ui.label(
                    RichText::new(l10n::text(loc, Key::NoticeLicenseLabel))
                        .small()
                        .color(w::text()),
                );
                egui::ScrollArea::vertical()
                    .id_salt("font-license-text")
                    .max_height(320.0)
                    .show(ui, |ui| {
                        // The license text is the upstream file, verbatim: never
                        // translated, wrapped only for the column.
                        ui.add(
                            egui::Label::new(
                                RichText::new(l10n::FONT_LICENSE_TEXT)
                                    .small()
                                    .monospace()
                                    .color(w::dim()),
                            )
                            .wrap(),
                        );
                    });
            });
        self.font_notice_open = open;
    }

    /// Queue one on-demand spike-observations request for the selected host.
    ///
    /// A read-only source is answered here, without setting the client flag:
    /// the panel explains the operator-token requirement and the literal never
    /// reaches the wire. Every other source sets the one-shot atomic the
    /// session loop swaps back to false before sending.
    fn request_spike_observations(&mut self, st: &mut State) {
        if self.cfg.active_source().is_none() {
            return;
        }
        st.observations.recv_ms = client::now_ms();
        if st.scope_read_only {
            st.observations.data = None;
            st.observations.status = ObservationsStatus::Refused;
            return;
        }
        st.observations.status = ObservationsStatus::Loading;
        self.spike_request.store(true, Ordering::Relaxed);
    }

    /// The on-demand spike-observations window (#137).
    ///
    /// Everything the reply says is shown as it says it: recording switch,
    /// both retention caps, coverage and every gap, truncation and unreadable
    /// counts, and a per-incarnation table keyed on `(boot, pid, start)`.
    /// Missing evidence is never smoothed into a flat line: an empty reply has
    /// its own reason (recording off, or nothing at 1 Hz), equal peaks say the
    /// data cannot name one culprit, and the 1 Hz blind spot is stated.
    fn spike_observations(&mut self, ctx: &egui::Context, st: &mut State) {
        if !self.spikes_open {
            self.spikes_was_open = false;
            return;
        }
        let loc = self.loc();
        // First open, or a fresh host whose State reset to Idle: ask once.
        if st.observations.status == ObservationsStatus::Idle {
            self.request_spike_observations(st);
        }
        let entering = !self.spikes_was_open;
        let host = self
            .cfg
            .active_source()
            .map(|s| s.name.clone())
            .unwrap_or_default();
        let mut open = self.spikes_open;
        let mut close_clicked = false;
        let mut refresh = false;
        let mut selected = self.spike_selected.clone();
        egui::Window::new(l10n::text(loc, Key::SpikeTitle))
            .id(egui::Id::unique("spike-observations-window"))
            .open(&mut open)
            .collapsible(false)
            .resizable(true)
            .default_width(660.0)
            .max_height(600.0)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                ui.set_min_width(520.0);
                ui.set_max_width(780.0);
                ui.horizontal(|ui| {
                    let r = ui.button(l10n::text(loc, Key::SpikeRefresh));
                    // A-3: egui does not move focus into a window it opens.
                    // Focus the first control once; later frames leave Tab
                    // alone so keyboard users can reach the rows.
                    if entering {
                        r.request_focus();
                    }
                    if r.clicked() {
                        refresh = true;
                    }
                    ui.label(
                        RichText::new(host.clone())
                            .small()
                            .monospace()
                            .color(w::dim()),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.button(l10n::text(loc, Key::SpikeClose)).clicked() {
                            close_clicked = true;
                        }
                    });
                });
                ui.separator();
                match &st.observations.status {
                    ObservationsStatus::Idle | ObservationsStatus::Loading => {
                        ui.label(
                            RichText::new(l10n::text(loc, Key::SpikeQuerying))
                                .monospace()
                                .color(w::dim()),
                        );
                    }
                    ObservationsStatus::Refused => {
                        ui.add(
                            egui::Label::new(
                                RichText::new(l10n::text(loc, Key::SpikeReadOnly))
                                    .strong()
                                    .color(w::warn()),
                            )
                            .wrap(),
                        );
                    }
                    ObservationsStatus::Unsupported => {
                        ui.add(
                            egui::Label::new(
                                RichText::new(l10n::text(loc, Key::SpikeUnsupported))
                                    .strong()
                                    .color(w::warn()),
                            )
                            .wrap(),
                        );
                        ui.label(
                            RichText::new(l10n::text(loc, Key::SpikeUnsupportedHint))
                                .small()
                                .color(w::dim()),
                        );
                    }
                    ObservationsStatus::Failed(reason) => {
                        ui.add(
                            egui::Label::new(
                                RichText::new(l10n::fmt(loc, Key::SpikeFailed, &[reason]))
                                    .strong()
                                    .color(w::bad()),
                            )
                            .wrap(),
                        );
                    }
                    ObservationsStatus::Ready => {
                        let Some(obs) = st.observations.data.as_ref() else {
                            ui.label(
                                RichText::new(l10n::text(loc, Key::SpikeNoCoverage))
                                    .color(w::dim()),
                            );
                            return;
                        };
                        draw_spike_data(ui, loc, obs, &mut selected);
                    }
                }
            });
        self.spikes_open = open;
        self.spikes_was_open = open;
        self.spike_selected = selected;
        if !open {
            self.spike_selected = None;
        }
        if refresh {
            self.request_spike_observations(st);
        }
    }

    /// Connection tab for the active source. True when Save was pressed.
    fn settings_connection(&mut self, ui: &mut Ui) -> bool {
        let loc = self.loc();
        let mut save = false;
        if let Some(s) = self.cfg.active_source() {
            ui.label(
                RichText::new(l10n::fmt(loc, Key::SourceLine, &[&s.name]))
                    .strong()
                    .color(w::text()),
            );
        } else {
            ui.label(RichText::new(l10n::text(loc, Key::NoSourcesAddUnder)).color(w::warn()));
        }
        // Slice A: a configured host whose agent is behind the newest release
        // raises a dismissible notice naming that target, the pinned upgrade
        // command for it (with a copy button) and the journal command that says
        // what happened if it stays behind. No automatic action: the operator
        // copies and runs it deliberately.
        let agent_target = self.agent_target();
        let outdated = version::should_show_agent_notice(
            self.agent_version_seen.as_deref(),
            &self.cfg.agent_update_dismissed,
            &agent_target,
        );
        if outdated {
            let command = version::agent_upgrade_command(&agent_target);
            let text = l10n::fmt(
                loc,
                Key::AgentOutdated,
                &[
                    &version::agent_version_label(self.agent_version_seen.as_deref())
                        .unwrap_or_default(),
                    &agent_target,
                    &command,
                    version::AGENT_UPGRADE_JOURNAL_COMMAND,
                ],
            );
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new(text).small().color(w::warn()));
                if ui
                    .small_button(l10n::text(loc, Key::BtnCopy))
                    .on_hover_text(l10n::text(loc, Key::HoverCopyCommand))
                    .clicked()
                {
                    ui.ctx().copy_text(command.clone());
                }
                if ui.small_button(l10n::text(loc, Key::BtnDismiss)).clicked() {
                    // Keyed by the normalized version so the same build is not
                    // re-announced after a restart, whichever way its raw
                    // string was spelled.
                    self.cfg.agent_update_dismissed = version::agent_version_key(
                        self.agent_version_seen.as_deref().unwrap_or_default(),
                    );
                    let _ = store::save_config(&self.cfg);
                    store::append_log(&format!(
                        "agent update notice dismissed version={}",
                        self.cfg.agent_update_dismissed
                    ));
                }
            });
            // Slice B (client half): the one-click push, desktop builds only.
            // The Store package has no downloader, so it keeps the notice.
            #[cfg(not(feature = "store"))]
            self.agent_upgrade_controls(ui);
            ui.add_space(4.0);
        }
        // Legacy carrier (#4 safeguard): this session authenticated through
        // the pre-0.5.3 `?token=` fallback, so the agent predates the header
        // token carrier — the token is not wrong. The pinned upgrade command
        // is the one in the outdated-agent notice above.
        let legacy_carrier = {
            let st = self.shared.lock().unwrap_or_else(|e| e.into_inner());
            st.legacy_carrier
        };
        if legacy_carrier {
            ui.label(
                RichText::new(l10n::text(loc, Key::LegacyCarrierNote))
                    .small()
                    .color(w::warn()),
            );
            ui.add_space(4.0);
        }
        // Connection-time guidance for the token this tab can overwrite: the
        // same transport fact the wizard and Sources carry, beside the URL
        // field that decides its second line.
        w::network_note(ui, loc, &self.url_edit);
        // The credential gate (issue 39, corrected for review finding 2): it is
        // closed only with zero sources, where Save has nothing to write onto
        // and adding the first host is the Sources pane's job. Any source opens
        // it, because a source that has never had a credential needs its first
        // one entered here and there is nothing to overwrite.
        let gate = self.connection_token_gate();
        egui::Grid::new("conn")
            .num_columns(2)
            .spacing([8.0, 6.0])
            .show(ui, |ui| {
                ui.label(l10n::text(loc, Key::LabelAgentUrl));
                ui.add(
                    egui::TextEdit::singleline(&mut self.url_edit)
                        .desired_width(300.0)
                        .hint_text(l10n::text(loc, Key::HintUrlShort)),
                )
                .accessible_name(l10n::text(loc, Key::LabelAgentUrl));
                ui.end_row();
                ui.label(l10n::text(loc, Key::LabelToken));
                // Disabled, not hidden: the field stays where it will be, and
                // the reason below says what to do first. `ui.add_enabled`
                // keeps the label visually and semantically disabled, and the
                // value still never renders (password field either way).
                ui.add_enabled(
                    gate,
                    egui::TextEdit::singleline(&mut self.token_edit)
                        .password(true)
                        .desired_width(300.0)
                        // Say what the field is for: with nothing stored (for
                        // example a migrated legacy config whose credential
                        // account no longer matches) "keep the saved token"
                        // would be a lie, so that hint is only shown when a
                        // token really is loaded.
                        .hint_text(l10n::text(
                            loc,
                            if self.token.is_some() {
                                Key::HintKeepSavedToken
                            } else {
                                Key::HintPasteToken
                            },
                        )),
                )
                .accessible_name(l10n::text(loc, Key::AccessAgentToken));
                ui.end_row();
                ui.label(l10n::text(loc, Key::LabelStored));
                ui.label(match &self.token_src {
                    TokenSource::Env => l10n::text(loc, Key::StoredEnv).to_string(),
                    TokenSource::Keyring => l10n::text(loc, Key::StoredKeyring).to_string(),
                    TokenSource::Missing => l10n::text(loc, Key::StoredMissing).to_string(),
                    TokenSource::Error(e) => l10n::fmt(loc, Key::StoredError, &[e]),
                });
                ui.end_row();
                ui.label(l10n::text(loc, Key::LabelAgentVersion));
                let v = match version::agent_version_label(self.agent_version_seen.as_deref()) {
                    Some(v) => v,
                    None => l10n::text(loc, Key::AgentVersionUnknown).to_string(),
                };
                ui.label(RichText::new(v).monospace().small().color(w::dim()));
                ui.end_row();
            });
        // One line, not a bare grey box: the gate's reason names the action.
        if !gate {
            ui.add(
                egui::Label::new(
                    RichText::new(l10n::text(loc, Key::TokenGateNoCredential))
                        .small()
                        .color(w::warn()),
                )
                .wrap(),
            );
        }
        ui.add_space(6.0);
        if let Some(p) = store::config_path() {
            ui.label(
                RichText::new(l10n::fmt(loc, Key::ConfigPath, &[&p.display().to_string()]))
                    .small()
                    .color(w::dim()),
            );
        }
        if let Some(p) = store::log_path() {
            ui.label(
                RichText::new(l10n::fmt(loc, Key::LogLine, &[&p.display().to_string()]))
                    .small()
                    .color(w::dim()),
            );
        }
        ui.horizontal(|ui| {
            if ui.button(l10n::text(loc, Key::BtnOpenLogs)).clicked()
                && let Err(e) = store::open_logs()
            {
                self.settings_msg = Some(open_logs_note(loc, e));
            }
            if ui
                .button(l10n::text(loc, Key::BtnCopySupportSummary))
                .clicked()
            {
                let m = self.support_summary_action(ui.ctx());
                self.settings_msg = Some(m);
            }
        });
        if let Some(m) = &self.settings_msg {
            ui.label(RichText::new(m).color(w::warn()));
        }
        // Save only means something for an existing source: with the gate
        // closed there is nothing to save onto, so the button is disabled and
        // the reason above says where to add the host.
        if ui
            .add_enabled(
                self.cfg.active_source().is_some(),
                egui::Button::new(l10n::text(loc, Key::BtnSaveReconnect)),
            )
            .clicked()
        {
            save = true;
        }
        save
    }

    fn save_settings(&mut self, ctx: &egui::Context) {
        let loc = self.loc();
        self.settings_msg = None;
        let url = self.url_edit.trim().to_string();
        // Taken up front: the field must not keep a typed secret across a
        // refused Save, and the value lives in exactly one place afterwards.
        let typed = std::mem::take(&mut self.token_edit);
        let t = typed.trim().to_string();
        if let Err(e) = client::connect_url(&url, None) {
            self.settings_msg = Some(l10n::fmt(loc, Key::BadUrl, &[&e.to_string()]));
            return;
        }
        // The Connection tab edits an existing source; adding one is the
        // Sources tab's job (issue 39). With no source there is nothing to
        // save, so say so instead of inventing a source from the URL — that
        // path used to be able to create the first source silently.
        if self.cfg.active_source().is_none() {
            self.settings_msg = Some(l10n::text(loc, Key::NoSourcesAddUnder).to_string());
            return;
        }
        let old_url = self.cfg.active_source().expect("checked above").url.clone();
        let mut url_changed = false;
        if let Some(s) = self.cfg.sources.get_mut(self.cfg.active) {
            // An edited address is an untested endpoint: its green Test record
            // belongs to the URL that was tested, so drop it here rather than
            // showing a stale mark on a row that never passed (review nit).
            s.url = url;
            url_changed = s.url != old_url;
            // A token typed here is the operator's manual token: it is
            // full scope again. A read-only token pasted by mistake is
            // caught by the first refusal, which downgrades the session.
            // Read the value taken at the top, never `token_edit`: the take
            // above empties the field, so a read here always saw nothing and
            // the reset never fired (#39 review finding 1). The rule itself is
            // shared with the wizard's Save (`setup::saved_scope`).
            s.scope = setup::saved_scope(!t.is_empty(), s.scope);
        }
        if url_changed {
            self.forget_probe_green(&old_url);
            // An edited address is a different endpoint under the same source
            // name, so everything admitted for the old one is stale: bump the
            // selection generation and drop the push state before the session
            // re-binds. Without this, an in-flight push or a mirrored metric
            // for the old address could apply to the new one. The push state
            // itself is compiled out of Store builds, so only the generation
            // is unconditional.
            self.selection_generation.fetch_add(1, Ordering::SeqCst);
            #[cfg(not(feature = "store"))]
            self.agent_upgrade.deselect();
        }
        if let Err(e) = store::save_config(&self.cfg) {
            self.settings_msg = Some(l10n::fmt(loc, Key::ConfigNotSaved, &[&e.to_string()]));
        }
        if !t.is_empty() {
            self.token = Some(t.clone());
            let user = self
                .cfg
                .active_source()
                .map(|s| s.name.clone())
                .unwrap_or_default();
            // This pane edits the source the session is connected to, so a
            // refused store keeps the token for this session (and says so).
            let written = CredentialWrite::new(
                true,
                store::save_token_for(&user, &t).map_err(|e| e.to_string()),
            );
            self.token_src = written.token_source();
            if let Some(e) = written.reason() {
                self.settings_msg = Some(l10n::fmt(loc, Key::TokenSessionOnly, &[e]));
            }
        }
        self.start_client(ctx);
    }

    /// Updates tab: current version, last check outcome, manual check.
    /// Compiled out of Store builds (no updater, no check state).
    #[cfg(not(feature = "store"))]
    fn settings_updates(&mut self, ui: &mut Ui) {
        let loc = self.loc();
        ui.label(
            RichText::new(format!("EbbTop {}", version::current_version()))
                .strong()
                .color(w::text()),
        );
        let status = match self.update.status() {
            UpdateStatus::Idle => l10n::text(loc, Key::UpdatesNeverChecked).to_string(),
            UpdateStatus::Checking => l10n::text(loc, Key::UpdatesChecking).to_string(),
            UpdateStatus::Available { version, .. } => {
                l10n::fmt(loc, Key::UpdatesAvailable, &[version])
            }
            UpdateStatus::UpToDate { version } => l10n::fmt(loc, Key::UpdatesUpToDate, &[version]),
            UpdateStatus::Failed(e) => l10n::fmt(loc, Key::UpdatesFailed, &[e]),
            UpdateStatus::Accepted { version, .. } => {
                l10n::fmt(loc, Key::UpdatesApproved, &[version])
            }
            UpdateStatus::Downloading { version, done } => l10n::fmt(
                loc,
                Key::UpdatesDownloading,
                &[version, &(done / 1_000_000).to_string()],
            ),
            UpdateStatus::Ready { version, .. } => {
                l10n::fmt(loc, Key::UpdatesReadyRestart, &[version])
            }
        };
        ui.label(RichText::new(status).monospace().color(w::dim()));
        // Update channel (#132): Stable by default; Dev opts into rolling
        // main builds. This pane is compiled out of Store builds, so the
        // picker never appears there. The Dev option carries the honest
        // hover (rolling main may break, GitHub build only, switch back
        // any time); the pick persists immediately like every other
        // setting here and applies from the next manual or due check.
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            ui.label(
                RichText::new(l10n::text(loc, Key::UpdateChannelLabel))
                    .strong()
                    .color(w::text()),
            );
            let mut chosen = None;
            for opt in store::UpdateChannel::ALL {
                let (key, hover) = match opt {
                    store::UpdateChannel::Stable => (Key::UpdateChannelStable, None),
                    store::UpdateChannel::Dev => {
                        (Key::UpdateChannelDev, Some(Key::UpdateChannelDevHover))
                    }
                };
                let mut label = ui.selectable_label(
                    self.cfg.resolved_update_channel() == opt,
                    l10n::text(loc, key),
                );
                if let Some(hover) = hover {
                    label = label.on_hover_text(l10n::text(loc, hover));
                }
                if label.clicked() && self.cfg.resolved_update_channel() != opt {
                    chosen = Some(opt);
                }
            }
            if let Some(opt) = chosen {
                self.set_update_channel(opt);
            }
        });
        ui.add_space(6.0);
        if ui.button(l10n::text(loc, Key::BtnCheckUpdates)).clicked() {
            self.start_update_check();
        }
        // Re-offer a declined-but-still-available release without
        // re-popping the dialog.
        if let UpdateStatus::Available { version, .. } = self.update.status() {
            let version = version.clone();
            ui.add_space(6.0);
            if ui
                .button(l10n::fmt(loc, Key::BtnDownloadUpdate, &[&version]))
                .clicked()
            {
                self.update_open = true;
                self.update.mark_notified();
            }
        }
    }

    /// Update dialog across the whole flow: prompt (Available), progress
    /// (Downloading), restart (Ready), and retry (Failed). Accepting moves
    /// to `Accepted`; the verified download starts on the next frame so
    /// the button click never blocks. Later declines and stays quiet
    /// until a newer release appears. Compiled out of Store builds.
    #[cfg(not(feature = "store"))]
    fn update_dialog(&mut self, ctx: &egui::Context) {
        let loc = self.loc();
        // Accepted is transient: kick off the download, then render the
        // resulting Downloading (or Failed) state below.
        if matches!(self.update.status(), UpdateStatus::Accepted { .. }) {
            self.begin_update_download();
        }
        enum Act {
            None,
            Accept,
            Decline,
            Restart,
            Recheck,
        }
        let mut act = Act::None;
        let mut open = self.update_open;

        let title: &str = match self.update.status() {
            UpdateStatus::Available { .. } | UpdateStatus::Accepted { .. } => {
                l10n::text(loc, Key::UpdateAvailTitle)
            }
            UpdateStatus::Downloading { .. } => l10n::text(loc, Key::UpdateDownloadingTitle),
            UpdateStatus::Ready { .. } => l10n::text(loc, Key::UpdateRestartTitle),
            UpdateStatus::Failed(_) => l10n::text(loc, Key::UpdateFailedTitle),
            _ => {
                self.update_open = false;
                return;
            }
        };
        // Fixed id: the title is localized, and window identity must not depend
        // on the locale.
        egui::Window::new(title)
            .id(egui::Id::unique("update-dialog"))
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                match self.update.status() {
                    UpdateStatus::Available {
                        version,
                        stable_migration,
                        min_agent,
                        ..
                    }
                    | UpdateStatus::Accepted {
                        version,
                        stable_migration,
                        min_agent,
                        ..
                    } => {
                        ui.label(l10n::fmt(
                            loc,
                            Key::UpdateAvailBody,
                            &[version, update::current_version()],
                        ));
                        // Dev -> Stable migration (#132): say plainly that
                        // the stable release for this Dev build's base is
                        // being offered, and that staying on Dev remains
                        // the user's Settings choice (accepting installs
                        // the stable; it never flips the channel).
                        if *stable_migration {
                            ui.label(l10n::text(loc, Key::UpdateStableMigrationNote));
                        }
                        // Agent preflight (safeguard #3): when this release
                        // crosses a breaking carrier change, warn about
                        // configured hosts whose agents are behind the new
                        // client's minimum, and about hosts that have not
                        // reported a version yet. Warning only — never a
                        // hard block (the legacy-carrier fallback keeps old
                        // agents working; a block would trap updates for
                        // unreachable/unknown hosts and cannot apply to
                        // Store builds). Shown on Available only; Accepted
                        // needs no warning. Clicking Download below after
                        // this warning is the acknowledgement.
                        if matches!(self.update.status(), UpdateStatus::Available { .. })
                            && let Some(min_agent) = min_agent
                        {
                            // Active host: live version seen this session
                            // (effective live-or-persisted), falling back
                            // to its persisted last version; every other
                            // host uses its persisted last version.
                            let sources: Vec<(String, Option<String>)> = self
                                .cfg
                                .sources
                                .iter()
                                .enumerate()
                                .map(|(i, s)| {
                                    let version = if i == self.cfg.active {
                                        self.agent_version_seen
                                            .clone()
                                            .or_else(|| s.last_agent_version.clone())
                                    } else {
                                        s.last_agent_version.clone()
                                    };
                                    (s.name.clone(), version)
                                })
                                .collect();
                            let preflight = update::agent_preflight(&sources, min_agent);
                            let min_label = version::agent_version_label(Some(min_agent))
                                .unwrap_or_else(|| format!("v{min_agent}"));
                            if !preflight.behind.is_empty() {
                                let behind = preflight.behind.join(", ");
                                ui.label(
                                    RichText::new(l10n::fmt(
                                        loc,
                                        Key::UpdateAgentsBehind,
                                        &[&behind, &min_label, &min_label],
                                    ))
                                    .color(w::warn()),
                                );
                            }
                            if !preflight.unknown.is_empty() {
                                let unknown = preflight.unknown.join(", ");
                                ui.label(
                                    RichText::new(l10n::fmt(
                                        loc,
                                        Key::UpdateAgentsUnknown,
                                        &[&unknown],
                                    ))
                                    .color(w::dim()),
                                );
                            }
                        }
                        ui.horizontal(|ui| {
                            if ui.button(l10n::text(loc, Key::BtnDownload)).clicked() {
                                act = Act::Accept;
                            }
                            if ui.button(l10n::text(loc, Key::BtnLater)).clicked() {
                                act = Act::Decline;
                            }
                        });
                    }
                    UpdateStatus::Downloading { version, done } => {
                        ui.label(l10n::fmt(
                            loc,
                            Key::UpdateDownloadingBody,
                            &[version, &(done / 1_000_000).to_string()],
                        ));
                    }
                    UpdateStatus::Ready { version, .. } => {
                        ui.label(l10n::fmt(loc, Key::UpdateReadyBody, &[version]));
                        ui.horizontal(|ui| {
                            if ui.button(l10n::text(loc, Key::BtnRestartUpdate)).clicked() {
                                act = Act::Restart;
                            }
                            if ui.button(l10n::text(loc, Key::BtnLater)).clicked() {
                                act = Act::Decline;
                            }
                        });
                    }
                    UpdateStatus::Failed(e) => {
                        let e = e.clone();
                        // `e` is the canonical English failure detail from the
                        // update worker: painted verbatim inside the localized frame.
                        ui.label(
                            RichText::new(l10n::fmt(loc, Key::UpdateFailedBody, &[&e]))
                                .color(w::warn()),
                        );
                        if ui.button(l10n::text(loc, Key::BtnCheckAgain)).clicked() {
                            act = Act::Recheck;
                        }
                    }
                    _ => {}
                }
            });
        match act {
            Act::None => {}
            Act::Accept => self.accept_update(),
            Act::Decline => {
                self.decline_update();
                open = false;
            }
            Act::Restart => self.restart_for_update(ctx),
            Act::Recheck => self.start_update_check(),
        }
        // Accepted is transient (download starts next frame); Failed stays
        // for retry; everything else terminal closes the dialog.
        let done = !matches!(
            self.update.status(),
            UpdateStatus::Available { .. }
                | UpdateStatus::Accepted { .. }
                | UpdateStatus::Downloading { .. }
                | UpdateStatus::Ready { .. }
                | UpdateStatus::Failed(_)
        );
        self.update_open = open && !done;
    }

    /// Start the verified download for the accepted release (spec design,
    /// section 2). On Windows the release's `install.ps1` rides along as a
    /// verified extra so the restart step has an installer. Resolves this
    /// platform's asset plus `SHA256SUMS` from
    /// the carried asset list; a platform with no served asset, or a
    /// release without the needed URLs, lands in `Failed` with the reason.
    /// Compiled out of Store builds.
    #[cfg(not(feature = "store"))]
    fn begin_update_download(&mut self) {
        let (version, assets) = match self.update.status() {
            UpdateStatus::Accepted {
                version, assets, ..
            } => (version.clone(), assets.clone()),
            _ => return,
        };
        let Some(asset) = core_update::asset_name_for_current_platform() else {
            self.update
                .set_failed("updates are not served for this platform".into());
            return;
        };
        let urls = match (
            core_update::release_asset_url(&assets, asset),
            core_update::release_asset_url(&assets, core_update::SUMS_ASSET),
        ) {
            (Some(a), Some(s)) => (a, s),
            _ => {
                self.update.set_failed(format!(
                    "release {version} has no download for this platform"
                ));
                return;
            }
        };
        let dest = update::download_dest_path(&version, asset);
        // Windows needs the installer script next to the exe for the
        // restart step; it shares the release's SHA256SUMS, so it rides
        // along as a verified extra on the same job. Other platforms apply
        // with system tools and download nothing extra.
        #[cfg(windows)]
        let extra = update::windows_installer_extra(&version, &assets, &urls.1);
        #[cfg(windows)]
        if extra.is_none() {
            self.update.set_failed(format!(
                "release {version} has no installer for this platform"
            ));
            return;
        }
        #[cfg(not(windows))]
        let extra: Option<update::ExtraDownload> = None;
        store::append_log(&format!(
            "update download start version={version} asset={asset}"
        ));
        self.update
            .start_download(version, urls.0, urls.1, asset.to_string(), dest, extra);
    }

    /// "Download update" pressed: approve and clear any earlier skip.
    #[cfg(not(feature = "store"))]
    fn accept_update(&mut self) {
        let version = match self.update.status() {
            UpdateStatus::Available { version, .. } => version.clone(),
            _ => return,
        };
        self.update.accept();
        self.cfg.update_skipped = String::new();
        let _ = store::save_config(&self.cfg);
        store::append_log(&format!("update accepted version={version}"));
    }

    /// "Later" pressed: decline and persist the skip for this tag; a
    /// newer release still prompts.
    #[cfg(not(feature = "store"))]
    fn decline_update(&mut self) {
        let version = match self.update.status() {
            UpdateStatus::Available { version, .. } | UpdateStatus::Ready { version, .. } => {
                version.clone()
            }
            _ => return,
        };
        // A Ready download stays on disk; declining only quiets the prompt.
        if matches!(self.update.status(), UpdateStatus::Available { .. }) {
            self.update.decline();
        } else {
            self.update.mark_notified();
        }
        self.cfg.update_skipped = version.clone();
        let _ = store::save_config(&self.cfg);
        store::append_log(&format!("update declined version={version}"));
        self.update_open = false;
    }

    /// "Restart to update" pressed: run the verified installer (Windows) or
    /// swap in the verified bundle (macOS), relaunch, and quit. Anything
    /// missing lands in `Failed` — a bad path never kills the running app.
    /// Compiled out of Store builds.
    #[cfg(not(feature = "store"))]
    fn restart_for_update(&mut self, ctx: &egui::Context) {
        let (version, path) = match self.update.status() {
            UpdateStatus::Ready { version, path } => (version.clone(), path.clone()),
            _ => return,
        };
        #[cfg(target_os = "macos")]
        {
            let exe = std::env::current_exe().unwrap_or_default();
            match update::app_bundle_dir(&exe) {
                None => self
                    .update
                    .set_failed("not running from EbbTop.app; replace the bundle by hand".into()),
                Some(bundle) => match update::apply_update_macos(&path, &bundle) {
                    Ok(()) => {
                        store::append_log(&format!(
                            "update applied version={version}; relaunching"
                        ));
                        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                    }
                    Err(e) => self.update.set_failed(e),
                },
            }
        }
        #[cfg(windows)]
        {
            let ps1 = update::windows_installer_dest(&version);
            match update::apply_update_windows(&path, &ps1) {
                Ok(()) => {
                    store::append_log(&format!("update applied version={version}; restarting"));
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
                Err(e) => self.update.set_failed(e),
            }
        }
        #[cfg(not(any(windows, target_os = "macos")))]
        {
            let _ = (ctx, &version, &path);
            self.update
                .set_failed("updates are not served for this platform".into());
        }
    }
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.draw(ui);
    }
}

#[allow(dead_code)]
pub fn style(ctx: &egui::Context) {
    style_with(ctx, false);
}

pub fn style_with(ctx: &egui::Context, compact: bool) {
    apply_style(ctx, &crate::theme::active(), compact);
}

/// Apply one palette's `Visuals` plus the density spacing. Split from
/// `style_with` so a theme change can repaint immediately and so tests can
/// style a context for a given palette without touching the thread's active
/// theme.
pub fn apply_style(ctx: &egui::Context, p: &crate::theme::Palette, compact: bool) {
    // egui 0.37 keeps one `Style` for dark and one for light, and
    // `set_visuals` writes only the slot for `ctx.theme()`. With the default
    // `ThemePreference::System`, an OS dark/light switch at runtime changes
    // `ctx.theme()`, so the other slot stays at egui's defaults and the window
    // falls back to them mid-session. EbbTop owns its palette — the Theme
    // setting is the single source of truth — so pin egui to the mode the
    // palette belongs to BEFORE writing the visuals, and an OS switch has no
    // effect (`an_os_theme_switch_at_runtime_keeps_the_palette`).
    ctx.set_theme(if crate::theme::active_is_light() {
        egui::ThemePreference::Light
    } else {
        egui::ThemePreference::Dark
    });
    ctx.set_visuals(crate::theme::visuals(p, crate::theme::active_is_light()));
    ctx.global_style_mut(|s| {
        // Density is a spacing constant only — zero per-frame cost.
        s.spacing.item_spacing = if compact {
            egui::vec2(4.0, 2.0)
        } else {
            egui::vec2(6.0, 3.0)
        };
        // WCAG 2.2 AA 2.5.8 (A-12): every interactive widget gets at
        // least the 24px minimum target height.
        s.spacing.interact_size.y = crate::theme::INTERACTIVE_MIN_H;
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use ebbtop_core::client::Event;
    use ebbtop_core::wire::{
        DiskInfo, DiskIo, GpuMetrics, Metrics, NetworkInfo, Process, ProcessGpu, Processes,
    };

    mod a11y;
    mod i53;
    mod l10n;

    /// First resolved instance of `kind` (tests that used the retired per-kind
    /// config fields read the one module list instead).
    fn module_of(cfg: &Config, kind: store::ModuleKind) -> store::ModuleEntry {
        cfg.module_list()
            .into_iter()
            .find(|m| m.kind == kind)
            .unwrap_or_else(|| panic!("no module of kind {kind:?}"))
    }

    /// Rewrite the first instance of `kind` in place.
    fn update_kind(
        cfg: &mut Config,
        kind: store::ModuleKind,
        f: impl FnOnce(&mut store::ModuleEntry),
    ) {
        let id = module_of(cfg, kind).id;
        cfg.update_module(id, f);
    }

    /// Set the first instance of `kind` collapsed/expanded.
    fn set_kind_collapsed(cfg: &mut Config, kind: store::ModuleKind, collapsed: bool) {
        update_kind(cfg, kind, |m| m.collapsed = collapsed);
    }

    /// Read the first instance of `kind`'s collapse state.
    fn kind_collapsed(cfg: &Config, kind: store::ModuleKind) -> bool {
        cfg.module_list()
            .into_iter()
            .find(|m| m.kind == kind)
            .is_some_and(|m| m.collapsed)
    }

    /// Set the process-table instance's persisted filter text.
    fn set_process_filter(cfg: &mut Config, text: &str) {
        update_kind(cfg, store::ModuleKind::ProcessTable, |m| {
            m.filter = (!text.is_empty()).then(|| text.to_string())
        });
    }

    /// Read the process-table instance's persisted filter text.
    fn process_filter(cfg: &Config) -> String {
        module_of(cfg, store::ModuleKind::ProcessTable)
            .filter
            .unwrap_or_default()
    }

    /// Set the workload-roll-up instance's clicked workload filter.
    fn set_workload_filter(cfg: &mut Config, key: Option<&str>) {
        update_kind(cfg, store::ModuleKind::Workloads, |m| {
            m.filter = key.map(str::to_string)
        });
    }

    fn fake_state(app: &App, now: u64) {
        let mut s = app.shared().lock().unwrap().clone();
        s.apply(Event::Connected, now);
        for k in 0..70u64 {
            let t = now - (70 - k) * 1000;
            s.apply(
                Event::Metrics {
                    m: Metrics {
                        sampled_at_ms: t,
                        cpu_total: (k % 100) as f32,
                        cpu_per_core: (0..12).map(|c| ((c * 7 + k) % 100) as f32).collect(),
                        mem_total: 32 << 30,
                        mem_used: 12 << 30,
                        swap_total: 8 << 30,
                        swap_used: 1 << 30,
                        hostname: "host-lab".into(),
                        cpu_temp_c: Some(51.0),
                        disks: vec![],
                        networks: vec![
                            NetworkInfo {
                                name: "lo".into(),
                                received: k * 10,
                                transmitted: k * 10,
                            },
                            NetworkInfo {
                                name: "wlp59s0".into(),
                                received: k * 1_000_000,
                                transmitted: k * 50_000,
                            },
                        ],
                        gpus: Some(vec![GpuMetrics {
                            name: "NVIDIA GeForce GTX 1650".into(),
                            utilization_gpu_pct: 37,
                            mem_used_bytes: 1 << 30,
                            mem_total_bytes: 4 << 30,
                            temperature_c: Some(56.0),
                            index: 0,
                        }]),
                        load_avg: Some([1.25, 0.9, 0.7]),
                        uptime_s: Some(453_201),
                        disk_io: vec![ebbtop_core::wire::DiskIo {
                            name: "nvme0n1".into(),
                            read_bytes: k * 4_000_000,
                            written_bytes: k * 1_000_000,
                        }],
                        cpu_model: Some("Intel(R) Core(TM) i7-9750H CPU @ 2.60GHz".into()),
                        // 0.6.0 is the first agent serving per-process GPU
                        // samples (field 11), so the fixture shows the
                        // GPU% / VRAM columns instead of gating them off.
                        agent_version: Some("0.6.0".into()),
                        boot_nonce: Some("00112233445566778899aabbccddeeff".into()),
                        arch: Some("x86_64".into()),
                    },
                    recv_ms: t + 3,
                },
                t,
            );
        }
        let mut rows: Vec<Process> = (1..=400)
            .map(|i| Process {
                pid: i,
                name: format!("proc{i}"),
                cpu_usage: 0.1,
                mem_bytes: 1 << 20,
                user: if i % 3 == 0 {
                    "root".into()
                } else {
                    "svc-user".into()
                },
                state: "Sleeping".into(),
                start_time_ms: 1_700_000_000_000 + i as u64,
                cgroup: String::new(),
                io_read_bps: None,
                io_write_bps: None,
                gpu: Vec::new(),
            })
            .collect();
        rows.push(Process {
            pid: 4242,
            name: "hottest-proc".into(),
            cpu_usage: 87.5,
            mem_bytes: 3 << 30,
            user: "svc-user".into(),
            state: "Runnable".into(),
            start_time_ms: 1_700_000_002_500,
            cgroup: String::new(),
            io_read_bps: None,
            io_write_bps: None,
            gpu: vec![ProcessGpu {
                device_index: 0,
                sm_pct: Some(62.3),
                mem_pct: Some(41.0),
                vram_bytes: Some(1536 << 20),
            }],
        });
        // Two of the 400 generic rows carry GPU samples, so the GPU% / VRAM
        // columns render values (and the rest render `–`): pid 1 on one device,
        // pid 2 on two devices, where the dominant SM is the second device
        // and VRAM is the sum across both.
        rows[0].gpu = vec![ProcessGpu {
            device_index: 0,
            sm_pct: Some(37.5),
            mem_pct: Some(25.0),
            vram_bytes: Some(512 << 20),
        }];
        rows[1].gpu = vec![
            ProcessGpu {
                device_index: 0,
                sm_pct: Some(12.0),
                mem_pct: Some(10.0),
                vram_bytes: Some(256 << 20),
            },
            ProcessGpu {
                device_index: 1,
                sm_pct: Some(45.0),
                mem_pct: Some(20.0),
                vram_bytes: Some(128 << 20),
            },
        ];
        s.apply(
            Event::Processes {
                p: Processes {
                    process_count: 401,
                    rows,
                    sampled_at_ms: now - 500,
                },
                recv_ms: now - 497,
            },
            now,
        );
        // Detail for the hottest pid: 30 points of CPU history so the
        // proc-detail graph has something to draw. Only shown when 4242 is
        // selected, so tests without a selection are unaffected.
        {
            use ebbtop_core::wire::{DetailedProcessInfo, ProcessMetricsResponse};
            for k in 0..30u64 {
                let cached = (now - (30 - k) * 1000) / 1000;
                s.apply(
                    Event::ProcessDetail {
                        d: ProcessMetricsResponse {
                            process: DetailedProcessInfo {
                                pid: 4242,
                                name: "hottest-proc".into(),
                                command: "hottest-proc".into(),
                                cpu_usage: 60.0 + (k as f32 % 30.0),
                                mem_bytes: 3 << 30,
                                virtual_mem_bytes: 4 << 30,
                                shared_mem_bytes: None,
                                thread_count: 3,
                                fd_count: None,
                                status: "Running".into(),
                                parent_pid: Some(1),
                                user_id: 1000,
                                group_id: 1000,
                                start_time: 1_762_500_000,
                                cpu_time_user: 0,
                                cpu_time_system: 0,
                                read_bytes: None,
                                write_bytes: None,
                                working_directory: None,
                                executable_path: None,
                                child_processes: vec![],
                                threads: vec![],
                            },
                            cached_at: cached,
                        },
                        recv_ms: now - (30 - k) * 1000 + 10,
                    },
                    now,
                );
            }
        }
        s.apply(
            Event::Disks {
                d: vec![DiskInfo {
                    name: "/dev/nvme0n1".into(),
                    total: 1 << 40,
                    available: 1 << 39,
                    temperature: None,
                    is_partition: false,
                }],
                recv_ms: now,
            },
            now,
        );
        *app.shared().lock().unwrap() = s;
    }

    /// Replace the fake process list with rows carrying real cgroup paths, so
    /// a screenshot shows several workload groups instead of one host group.
    fn workload_rows(app: &App, now: u64) {
        const PG: &str = "65326a2caf20c491810c381f5b09e81c74c0fef5819e05ddd4205ec0335d25d7";
        const HS: &str = "f2e4d8568a2bbe0a6d80e69459da094966a34b4695c4dc5488f09d440eb06db9";
        const CI: &str = "38e7002d091ca2f3a0c1d3c39f32a1f3d8f9b1a0";
        let base = "/user.slice/user-1000.slice/user@1000.service/app.slice";
        let mk = |pid: u32, name: &str, user: &str, mem: u64, cpu: f32, cg: String| Process {
            pid,
            name: name.into(),
            cpu_usage: cpu,
            mem_bytes: mem,
            user: user.into(),
            state: "Sleeping".into(),
            start_time_ms: 1_700_000_000_000 + pid as u64,
            cgroup: cg,
            io_read_bps: None,
            io_write_bps: None,
            gpu: Vec::new(),
        };
        let mut rows = vec![
            mk(1, "systemd", "root", 16 << 20, 0.2, "/init.scope".into()),
            mk(
                2730,
                "postgres",
                "100998",
                640 << 20,
                3.4,
                format!("{base}/atlas-db.service/libpod-payload-{PG}"),
            ),
            mk(
                2862,
                "postgres",
                "100998",
                240 << 20,
                1.1,
                format!("{base}/atlas-db.service/libpod-payload-{PG}"),
            ),
            mk(
                2727,
                "conmon",
                "svc-user",
                3 << 20,
                0.4,
                format!("{base}/atlas-db.service/runtime"),
            ),
            mk(
                2920,
                "atlas-search-api",
                "svc-user",
                900 << 20,
                6.2,
                format!("{base}/atlas-search.service/libpod-payload-{HS}"),
            ),
            mk(
                2855,
                "postgres",
                "100998",
                180 << 20,
                0.9,
                format!("{base}/atlas-search.service/libpod-payload-{HS}"),
            ),
            mk(
                2853,
                "conmon",
                "svc-user",
                2 << 20,
                0.3,
                format!("{base}/atlas-search.service/runtime"),
            ),
            mk(
                2066,
                "Runner.Worker",
                "svc-user",
                210 << 20,
                2.7,
                format!("{base}/ci-runner.service/libpod-payload-{CI}"),
            ),
            mk(
                2061,
                "node",
                "svc-user",
                300 << 20,
                4.0,
                format!("{base}/ci-runner.service/libpod-payload-{CI}"),
            ),
            mk(
                2106,
                "home-gw",
                "svc-user",
                660 << 20,
                0.8,
                format!("{base}/home-gw.service"),
            ),
        ];
        // Two rows carry GPU samples (issue #143) so the Store shots show
        // values in the GPU% / VRAM columns, not only dashes: the
        // highest-CPU row on one device, and one row on two devices
        // (dominant SM on the second, VRAM summed across both).
        rows[4].gpu = vec![ProcessGpu {
            device_index: 0,
            sm_pct: Some(48.6),
            mem_pct: Some(35.0),
            vram_bytes: Some(768 << 20),
        }];
        rows[8].gpu = vec![
            ProcessGpu {
                device_index: 0,
                sm_pct: Some(9.4),
                mem_pct: Some(5.0),
                vram_bytes: Some(128 << 20),
            },
            ProcessGpu {
                device_index: 1,
                sm_pct: Some(23.1),
                mem_pct: Some(12.0),
                vram_bytes: Some(256 << 20),
            },
        ];
        let shared = app.shared();
        let mut s = shared.lock().unwrap();
        s.apply(
            Event::Processes {
                p: Processes {
                    process_count: rows.len() as u64,
                    rows,
                    sampled_at_ms: now,
                },
                recv_ms: now,
            },
            now,
        );
    }

    fn texts(shapes: &[egui::epaint::ClippedShape]) -> Vec<String> {
        fn walk(s: &egui::Shape, out: &mut Vec<String>) {
            match s {
                egui::Shape::Text(t) => out.push(t.galley.text().to_string()),
                egui::Shape::Vec(v) => v.iter().for_each(|x| walk(x, out)),
                _ => {}
            }
        }
        let mut out = vec![];
        shapes.iter().for_each(|c| walk(&c.shape, &mut out));
        out
    }

    fn render(app: &mut App, w: f32, h: f32) -> Vec<String> {
        render_with(app, w, h, vec![])
    }

    /// Like `render`, but the second frame carries raw input events (key
    /// presses the harness needs to observe). Focus is forced on: the
    /// headless context starts unfocused, so keys would otherwise not land.
    fn render_with(app: &mut App, w: f32, h: f32, events: Vec<egui::Event>) -> Vec<String> {
        render_age(app, w, h, events, Some(0))
    }

    /// Render with the newest metrics sample pinned to a fixed age. The
    /// status badge flips LIVE to STALE after 2 s of wall clock, so a render
    /// that lands late under a parallel test run would otherwise render STALE
    /// for a fixture that was live when it was applied. Tests that assert the
    /// badge state it here (Some(5_000) for STALE) instead of relying on
    /// scheduling.
    fn render_age(
        app: &mut App,
        w: f32,
        h: f32,
        events: Vec<egui::Event>,
        age_ms: Option<u64>,
    ) -> Vec<String> {
        let ctx = egui::Context::default();
        style(&ctx);
        let mut last = vec![];
        let mut pending = Some(events);
        for _ in 0..3 {
            if let Some(age) = age_ms {
                let shared = app.shared();
                let mut s = shared.lock().unwrap();
                if s.last_new_sample_recv_ms != 0 {
                    s.last_new_sample_recv_ms = client::now_ms().saturating_sub(age);
                }
            }
            let mut input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(w, h),
                )),
                focused: true,
                ..Default::default()
            };
            if let Some(evs) = pending.take() {
                input.events = evs;
            }
            let mut out = ctx.run_ui(input, |ui| app.draw(ui));
            out.textures_delta.clear(); // no renderer in tests
            last = texts(&out.shapes);
        }
        last
    }

    fn esc_key() -> egui::Event {
        egui::Event::Key {
            key: egui::Key::Escape,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Default::default(),
        }
    }

    fn enter_key() -> egui::Event {
        egui::Event::Key {
            key: egui::Key::Enter,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Default::default(),
        }
    }

    /// Invariant 1 + 2: the top region reads as the app's bar — its own flat
    /// fill lifted from the palette (distinct from the page), a 1 px rule on
    /// its bottom edge spanning the whole window, and the product name at the
    /// leading edge ahead of the connection status.
    ///
    /// Literal colours and literal text only: no symbol from this card's
    /// implementation appears here, so the same body compiles and runs against
    /// the parent commit, where it fails (no wordmark, no bar fill, no rule).
    #[test]
    fn top_bar_has_brand_and_full_width_rule() {
        const BAR_FILL: Color32 = Color32::from_rgb(0x1e, 0x21, 0x28);
        const BAR_RULE: Color32 = Color32::from_rgb(0x3b, 0x58, 0x6e);
        const PAGE_BG: Color32 = Color32::from_rgb(0x10, 0x12, 0x16);
        const BRAND: &str = "EbbTop";
        for (w, h) in [(960.0f32, 1040.0f32), (1920.0, 1080.0), (640.0, 520.0)] {
            let mut app = App::with(Config::default(), Some("t".into()), TokenSource::Env, None);
            app.onboard = None;
            fake_state(&app, client::now_ms());
            let ctx = egui::Context::default();
            style(&ctx);
            let shapes = frame(&ctx, &mut app, w, h, vec![]);
            let fills = fill_rects(&shapes);
            let labels = text_rects(&shapes);

            // Top-region wide fills, for assertions that fail to find one.
            let wide: Vec<(String, f32, f32, f32)> = fills
                .iter()
                .filter(|(r, _)| r.top() < 40.0 && r.width() > w * 0.5)
                .map(|(r, c)| (format!("{c:?}"), r.top(), r.bottom(), r.width()))
                .collect();

            // (1a) Own fill: full width, flat, at the top, distinct from BG.
            let bar = fills
                .iter()
                .find(|(r, c)| *c == BAR_FILL && r.top() <= 0.5 && (r.width() - w).abs() < 1.0)
                .unwrap_or_else(|| {
                    panic!("{w}x{h}: no bar fill in the palette colour; wide top fills: {wide:?}")
                })
                .0;
            assert_ne!(
                BAR_FILL, PAGE_BG,
                "{w}x{h}: the bar must not be the page fill"
            );
            assert!(
                bar.height() >= 24.0,
                "{w}x{h}: bar reads as a strip, not a bar: {bar:?}"
            );
            assert!(
                bar.height() <= 46.0,
                "{w}x{h}: the bar grew past the 6 px budget over the 24px target floor (40 -> {}): {bar:?}",
                bar.height()
            );
            assert!(
                fills
                    .iter()
                    .any(|(r, c)| *c == PAGE_BG && r.width() > w * 0.9 && r.top() >= bar.bottom()),
                "{w}x{h}: page fill must begin below the bar: {fills:?}"
            );

            // (1b) 1 px rule on the bar's bottom edge, full window width.
            let rule = fills
                .iter()
                .find(|(r, c)| {
                    *c == BAR_RULE && (r.height() - 1.0).abs() < 0.01 && (r.width() - w).abs() < 1.0
                })
                .unwrap_or_else(|| {
                    panic!("{w}x{h}: no full-width bottom rule; wide top fills: {wide:?}")
                })
                .0;
            assert!(
                (rule.bottom() - bar.bottom()).abs() < 0.01,
                "{w}x{h}: the rule must sit on the bar's bottom edge: {rule:?} {bar:?}"
            );

            // (2) Branded: the product name at the leading edge, before the
            // connection status.
            let brand = labels
                .iter()
                .find(|(s, _)| s == BRAND)
                .unwrap_or_else(|| panic!("{w}x{h}: no wordmark on the bar: {:?}", texts(&shapes)))
                .1;
            assert!(
                brand.left() < 20.0,
                "{w}x{h}: wordmark must lead the bar: {brand:?}"
            );
            let live = labels
                .iter()
                .find(|(s, _)| s.contains(" LIVE "))
                .unwrap_or_else(|| panic!("{w}x{h}: no status label"))
                .1;
            assert!(
                brand.right() <= live.left(),
                "{w}x{h}: wordmark must precede the status: {brand:?} {live:?}"
            );
        }
    }

    /// Invariant 3: every control the bar carried still renders, in the state
    /// it reports, and the buttons it owns still flip the state they flipped
    /// before. A parity guard: nothing here comes from the bar's new code, so
    /// it also runs green on the parent commit.
    #[test]
    fn top_bar_keeps_every_control() {
        let now = client::now_ms();
        let has = |t: &[String], s: &str| t.iter().any(|x| x.contains(s));

        let mut app = App::with(Config::default(), Some("t".into()), TokenSource::Env, None);
        app.onboard = None;
        fake_state(&app, now);
        // Connection dot + chip, host name, age chip with its diagnostics.
        let t = render_age(&mut app, 960.0, 1040.0, vec![], Some(0));
        assert!(has(&t, " LIVE "), "live chip: {t:?}");
        assert!(has(&t, "host-lab"), "host name: {t:?}");
        assert!(has(&t, "age "), "age chip: {t:?}");
        let t = render_age(&mut app, 960.0, 1040.0, vec![], Some(5_000));
        assert!(has(&t, " STALE "), "stale chip: {t:?}");
        // Connection reason note.
        app.shared().lock().unwrap().apply(
            Event::Disconnected {
                reason: "refused".into(),
                retry_in: std::time::Duration::from_secs(3),
            },
            now,
        );
        let t = render(&mut app, 960.0, 1040.0);
        assert!(has(&t, " DOWN "), "down chip: {t:?}");
        assert!(has(&t, "refused; retry"), "connection reason note: {t:?}");
        // CONNECTING, with the attempt note past the first try.
        let mut app = App::with(Config::default(), Some("t".into()), TokenSource::Env, None);
        app.onboard = None;
        app.shared()
            .lock()
            .unwrap()
            .apply(Event::Connecting { attempt: 2 }, now);
        let t = render(&mut app, 960.0, 1040.0);
        assert!(has(&t, " CONNECTING "), "connecting chip: {t:?}");
        assert!(has(&t, "attempt 2"), "attempt note: {t:?}");

        // Kill refusal survives in the bar, wide and narrow.
        let mut app = App::with(Config::default(), Some("t".into()), TokenSource::Env, None);
        app.onboard = None;
        fake_state(&app, now);
        app.shared().lock().unwrap().apply(
            Event::KillResult {
                r: ebbtop_core::wire::KillResult {
                    ok: false,
                    pid: 4242,
                    signal: "TERM".into(),
                    error: Some("pid 1".into()),
                },
                recv_ms: now,
            },
            now,
        );
        for (w, h) in [(960.0f32, 1040.0f32), (640.0, 520.0)] {
            let t = render(&mut app, w, h);
            assert!(
                has(&t, "kill 4242 refused: pid 1"),
                "{w}: kill refusal: {t:?}"
            );
        }

        // Release prompt and its Update button. Store builds have neither:
        // the bar carries no update note (see the store render test below).
        #[cfg(not(feature = "store"))]
        {
            let app = App::with(Config::default(), Some("t".into()), TokenSource::Env, None);
            let mut app = app;
            app.onboard = None;
            fake_state(&app, now);
            app.update.start(|| Ok("v99.7.0".into()));
            settle_update(&mut app);
            let t = render(&mut app, 960.0, 1040.0);
            assert!(has(&t, "update v99.7.0 ready"), "update prompt: {t:?}");
            assert!(t.iter().any(|x| x == "Update"), "Update button: {t:?}");
        }

        // Source picker only when there is a choice, and its labels.
        let mut app = App::with(two_source_cfg(), Some("t".into()), TokenSource::Env, None);
        app.onboard = None;
        fake_state(&app, now);
        let t = render(&mut app, 960.0, 1040.0);
        assert!(has(&t, "source"), "source picker: {t:?}");

        // The buttons still act: each click flips what it flipped before.
        let mut app = App::with(Config::default(), Some("t".into()), TokenSource::Env, None);
        app.onboard = None;
        fake_state(&app, now);
        let ctx = egui::Context::default();
        style(&ctx);
        let (w, h) = (960.0f32, 1040.0f32);
        let click = |ctx: &egui::Context, app: &mut App, label: &str| {
            let shapes = frame(ctx, app, w, h, vec![]);
            let target = text_rects(&shapes)
                .into_iter()
                .find(|(s, _)| s == label)
                .unwrap_or_else(|| panic!("no {label:?} control in the bar: {:?}", texts(&shapes)))
                .1
                .center();
            let btn = |pressed: bool| egui::Event::PointerButton {
                pos: target,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: Default::default(),
            };
            frame(ctx, app, w, h, vec![egui::Event::PointerMoved(target)]);
            frame(ctx, app, w, h, vec![btn(true)]);
            frame(ctx, app, w, h, vec![btn(false)]);
            frame(ctx, app, w, h, vec![])
        };
        assert!(!app.cfg.compact, "setup: density starts off");
        click(&ctx, &mut app, "Dense");
        assert!(app.cfg.compact, "the Dense toggle must still flip density");
        assert_eq!(app.cfg.window_s, 60, "setup: the 60 s window is active");
        click(&ctx, &mut app, "5m");
        assert_eq!(
            app.cfg.window_s, 300,
            "the 5m toggle must still switch the window"
        );
        click(&ctx, &mut app, "60s");
        assert_eq!(
            app.cfg.window_s, 60,
            "the 60s toggle must still switch the window"
        );
        assert!(!app.settings_open, "setup: settings closed");
        click(&ctx, &mut app, "Settings");
        assert!(
            app.settings_open,
            "the Settings button must still open settings"
        );

        // The bar's Update button still opens the update dialog. draw() pops
        // that dialog on its own for a fresh version, so close it first and
        // click the bar's own prompt. Store builds have no such button.
        #[cfg(not(feature = "store"))]
        {
            let mut app = App::with(Config::default(), Some("t".into()), TokenSource::Env, None);
            app.onboard = None;
            fake_state(&app, now);
            app.update.start(|| Ok("v99.7.0".into()));
            settle_update(&mut app);
            let ctx = egui::Context::default();
            style(&ctx);
            frame(&ctx, &mut app, w, h, vec![]);
            app.update_open = false;
            let t = texts(&frame(&ctx, &mut app, w, h, vec![]));
            assert!(
                has(&t, "update v99.7.0 ready"),
                "update prompt in the bar: {t:?}"
            );
            click(&ctx, &mut app, "Update");
            assert!(
                app.update_open,
                "the bar's Update button must still open the dialog"
            );
        }
    }

    #[test]
    fn renders_at_half_full_and_minimum_width() {
        for (w, h) in [(960.0, 1000.0), (1920.0, 1080.0), (480.0, 420.0)] {
            let mut app = App::with(Config::default(), Some("t".into()), TokenSource::Env, None);
            fake_state(&app, client::now_ms());
            let t = render(&mut app, w, h);
            let has = |s: &str| t.iter().any(|x| x.contains(s));
            assert!(has(" LIVE "), "{w}: status not LIVE: {t:?}");
            assert!(has("host-lab"), "{w}");
            assert!(
                has("hottest-proc"),
                "{w}: top cpu process not first visible row"
            );
            assert!(has("87.5"), "{w}");
            assert!(has("C11"), "{w}: per-core meters missing");
            assert!(has("wlp59s0"), "{w}: busiest non-lo iface not default");
            assert!(has("nvme0n1"), "{w}");
            assert!(has("401 of 401"), "{w}");
            assert!(has("load 1.25 0.90 0.70"), "{w}");
            assert!(has("up 5d 5h"), "{w}");
            // At the minimum size the disk and GPU boxes sit in the scrolled
            // part of the upper area, so check them only when wide enough.
            if w >= 960.0 {
                // At 1000px tall the taller 24px targets push the disk
                // rate row below the top scroll fold (A-12 density
                // cost, recorded in the audit A-5 census); it renders
                // at 1080px and on scroll.
                if h >= 1080.0 {
                    assert!(
                        t.iter().any(|x| x.contains("nvme0n1 r")),
                        "{w}: busiest-disk graph missing: {t:?}"
                    );
                }
                assert!(
                    t.iter().any(|x| x.contains("GTX 1650")),
                    "{w}: GPU name missing"
                );
                assert!(t.iter().any(|x| x.contains("37%")), "{w}: GPU load missing");
                assert!(
                    t.iter().any(|x| x.contains("56°C")),
                    "{w}: GPU temp missing"
                );
                assert!(
                    t.iter().any(|x| x.contains("1.0 GiB / 4.0 GiB")),
                    "{w}: VRAM missing"
                );
            }
        }
    }

    #[test]
    fn collapsed_panels_hide_content_but_keep_title() {
        let mut cfg = Config::default();
        set_kind_collapsed(&mut cfg, store::ModuleKind::Cpu, true);
        set_kind_collapsed(&mut cfg, store::ModuleKind::Gpu, true);
        let mut app = App::with(cfg, Some("t".into()), TokenSource::Env, None);
        fake_state(&app, client::now_ms());
        let t = render(&mut app, 1920.0, 1080.0);
        assert!(
            t.iter().any(|x| x.contains("> cpu")),
            "collapsed cpu title missing: {t:?}"
        );
        assert!(
            !t.iter().any(|x| x.contains("69.0%")),
            "cpu content should be hidden"
        );
        assert!(
            t.iter().any(|x| x.contains("> gpu")),
            "collapsed gpu title missing"
        );
        // The header line itself carries the model (stays visible collapsed),
        // so the body is what has to disappear: per-GPU row label and the
        // VRAM meter line (the process table's VRAM column, issue #143,
        // is a different surface and stays).
        assert!(
            !t.iter().any(|x| x.starts_with("VRAM:")),
            "gpu content should be hidden: {t:?}"
        );
        assert!(
            !t.iter().any(|x| x.contains("G0 ")),
            "gpu body row should be hidden: {t:?}"
        );
        // Expand again: titles flip back to v.
        set_kind_collapsed(&mut app.cfg, store::ModuleKind::Cpu, false);
        set_kind_collapsed(&mut app.cfg, store::ModuleKind::Gpu, false);
        let t = render(&mut app, 1920.0, 1080.0);
        assert!(t.iter().any(|x| x.contains("v cpu")));
        assert!(t.iter().any(|x| x.contains("GTX 1650")));
    }

    /// One panel header is a single galley (arrow + type label + model), so
    /// the header text is exactly the shape that starts with `> kind`/`v kind`.
    /// Matching on the boundary keeps `cpu` from also matching `cpu-something`.
    fn header_text(t: &[String], kind: &str) -> Option<String> {
        t.iter()
            .find(|s| {
                ["> ", "v "].iter().any(|a| {
                    s.strip_prefix(a).is_some_and(|r| {
                        r == kind
                            || r.strip_prefix(kind)
                                .is_some_and(|rest| rest.starts_with(" · "))
                    })
                })
            })
            .cloned()
    }

    /// GPU model rides on the header line and survives collapsing. Applied
    /// unchanged to the base commit this fails: the base header is bare
    /// `> gpu` with no model anywhere while collapsed.
    #[test]
    fn gpu_header_shows_model_when_collapsed() {
        let mut cfg = Config::default();
        set_kind_collapsed(&mut cfg, store::ModuleKind::Gpu, true);
        let mut app = App::with(cfg, Some("t".into()), TokenSource::Env, None);
        fake_state(&app, client::now_ms());
        let t = render(&mut app, 1920.0, 1080.0);
        let h = header_text(&t, "gpu").unwrap_or_else(|| panic!("gpu header missing: {t:?}"));
        assert!(
            h.contains("GTX 1650"),
            "collapsed gpu header must name the model: {h:?}"
        );
        // Same short form the body rows use: the "NVIDIA " prefix is stripped.
        assert!(
            !h.contains("NVIDIA"),
            "header must use the body's short form: {h:?}"
        );
        assert!(
            h.starts_with("> gpu"),
            "collapsed header keeps the > glyph: {h:?}"
        );
        // The body really is hidden (the model in the header is all that is
        // left): the VRAM meter line is gone, even though the process table's
        // new VRAM column (issue #143) still shows its own header.
        assert!(
            !t.iter().any(|x| x.starts_with("VRAM:")),
            "collapsed gpu body leaked: {t:?}"
        );
        // Expanded: the header keeps the same model.
        set_kind_collapsed(&mut app.cfg, store::ModuleKind::Gpu, false);
        let t = render(&mut app, 1920.0, 1080.0);
        let h = header_text(&t, "gpu").expect("gpu header while expanded");
        assert!(
            h.starts_with("v gpu") && h.contains("GTX 1650"),
            "expanded header: {h:?}"
        );
        // Invariant 6: the per-GPU body row keeps its own `G0` label and the
        // full name (tooltip source) is untouched by the header going short.
        assert!(
            t.iter().any(|x| x.contains("G0 GeForce GTX 1650")),
            "per-GPU body row must keep its G0 label: {t:?}"
        );
    }

    /// CPU model rides on the header line and survives collapsing, in both
    /// states. The revert probe (header call site switched back to the plain
    /// `panel`) leaves this compiling and fails on the model assertion.
    #[test]
    fn cpu_header_shows_model_when_collapsed() {
        let mut cfg = Config::default();
        set_kind_collapsed(&mut cfg, store::ModuleKind::Cpu, true);
        let mut app = App::with(cfg, Some("t".into()), TokenSource::Env, None);
        fake_state(&app, client::now_ms());
        let t = render(&mut app, 1920.0, 1080.0);
        let h = header_text(&t, "cpu").unwrap_or_else(|| panic!("cpu header missing: {t:?}"));
        assert!(
            h.starts_with("> cpu"),
            "collapsed header keeps the > glyph: {h:?}"
        );
        assert!(
            h.contains("i7-9750H"),
            "collapsed cpu header must name the model: {h:?}"
        );
        set_kind_collapsed(&mut app.cfg, store::ModuleKind::Cpu, false);
        let t = render(&mut app, 1920.0, 1080.0);
        let h = header_text(&t, "cpu").expect("cpu header while expanded");
        assert!(
            h.starts_with("v cpu") && h.contains("i7-9750H"),
            "expanded header: {h:?}"
        );
    }

    /// The three sizes `screenshot` writes. The model must be on both headers
    /// at every one, so the committed snapshots are not the only evidence.
    #[test]
    fn headers_show_models_at_every_snapshot_size() {
        for (w, h) in [(960.0f32, 1040.0f32), (1920.0, 1080.0), (640.0, 520.0)] {
            let mut app = App::with(Config::default(), Some("t".into()), TokenSource::Env, None);
            app.onboard = None;
            fake_state(&app, client::now_ms());
            let t = render(&mut app, w, h);
            let cpu = header_text(&t, "cpu").unwrap_or_else(|| panic!("{w}x{h}: no cpu header"));
            let gpu = header_text(&t, "gpu").unwrap_or_else(|| panic!("{w}x{h}: no gpu header"));
            assert!(
                cpu.contains("i7-9750H"),
                "{w}x{h}: cpu model missing: {cpu:?}"
            );
            assert!(
                gpu.contains("GTX 1650"),
                "{w}x{h}: gpu model missing: {gpu:?}"
            );
        }
    }

    /// Legacy agent (`cpu_model == None`) and a host with no GPUs: the header
    /// is the type label alone — no separator, no `None`/`unknown` filler,
    /// and the window still renders end to end.
    #[test]
    fn headers_show_label_alone_without_model() {
        let mut cfg = Config::default();
        set_kind_collapsed(&mut cfg, store::ModuleKind::Cpu, true);
        let mut app = App::with(cfg, Some("t".into()), TokenSource::Env, None);
        fake_state(&app, client::now_ms());
        {
            let shared = app.shared();
            let mut s = shared.lock().unwrap();
            let m = s.metrics.as_mut().unwrap();
            m.cpu_model = None; // legacy agent
            m.gpus = None; // no GPU on this host
        }
        let t = render(&mut app, 1920.0, 1080.0);
        assert_eq!(
            header_text(&t, "cpu").as_deref(),
            Some("> cpu"),
            "absent model must leave the bare label, no dangling separator: {t:?}"
        );
        assert!(
            header_text(&t, "gpu").is_none(),
            "no gpu panel without GPUs: {t:?}"
        );
        assert!(
            !t.iter().any(|x| x.contains("None")),
            "placeholder leaked: {t:?}"
        );
        assert!(
            !t.iter().any(|x| x.contains("unknown")),
            "placeholder leaked: {t:?}"
        );
        // End to end still renders: the window, and the cpu body once expanded.
        assert!(
            t.iter().any(|x| x.contains("host-lab")),
            "window must still render: {t:?}"
        );
        set_kind_collapsed(&mut app.cfg, store::ModuleKind::Cpu, false);
        let t = render(&mut app, 1920.0, 1080.0);
        assert_eq!(
            header_text(&t, "cpu").as_deref(),
            Some("v cpu"),
            "expanded header without a model is still the bare label: {t:?}"
        );
        assert!(
            t.iter().any(|x| x.contains("C11")),
            "cpu body must still render: {t:?}"
        );
    }

    /// A header click still toggles the panel after the label gained the model:
    /// the click target is the same response, and the whole header line (label
    /// + model) toggles, in both directions.
    #[test]
    fn header_click_still_toggles_the_panel() {
        let mut app = App::with(Config::default(), Some("t".into()), TokenSource::Env, None);
        app.onboard = None;
        fake_state(&app, client::now_ms());
        let ctx = egui::Context::default();
        style(&ctx);
        let (w, h) = (1920.0, 1080.0);
        let s0 = frame(&ctx, &mut app, w, h, vec![]);
        // Aim at the *model* part of the cpu header: dots after the label, so
        // the toggle does not depend on hitting the two glyph words.
        let (text, rect) = text_rects(&s0)
            .into_iter()
            .find(|(s, _)| s.starts_with("v cpu"))
            .expect("cpu header");
        assert!(
            text.contains("i7-9750H"),
            "header carries the model: {text:?}"
        );
        let target = egui::pos2(rect.right() - 6.0, rect.center().y);

        let click = |ctx: &egui::Context, app: &mut App| {
            let btn = |pressed: bool| egui::Event::PointerButton {
                pos: target,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: Default::default(),
            };
            frame(ctx, app, w, h, vec![egui::Event::PointerMoved(target)]);
            frame(ctx, app, w, h, vec![btn(true)]);
            frame(ctx, app, w, h, vec![btn(false)]);
            // The toggle lands during the click frame; the next frame paints
            // the new arrow and body state.
            frame(ctx, app, w, h, vec![])
        };
        let s = click(&ctx, &mut app);
        assert!(
            kind_collapsed(&app.cfg, store::ModuleKind::Cpu),
            "clicking the header must collapse the cpu panel"
        );
        let t = texts(&s);
        let h_text = header_text(&t, "cpu").expect("collapsed cpu header");
        assert!(
            h_text.starts_with("> cpu") && h_text.contains("i7-9750H"),
            "collapsed after the click, model still visible: {h_text:?}"
        );

        let s = click(&ctx, &mut app);
        assert!(
            !kind_collapsed(&app.cfg, store::ModuleKind::Cpu),
            "a second click must expand it again"
        );
        let t = texts(&s);
        let h_text = header_text(&t, "cpu").expect("expanded cpu header");
        assert!(
            h_text.starts_with("v cpu") && h_text.contains("i7-9750H"),
            "expanded after the click, model still visible: {h_text:?}"
        );
    }

    /// Height of the text line box each rendered `Shape::Text` occupies, in
    /// the same frame: the rect the renderer fills for that string. Reads
    /// only shapes already painted, so it measures the canvas, not a style.
    fn line_boxes(shapes: &[egui::epaint::ClippedShape]) -> Vec<(String, f32)> {
        fn walk(s: &egui::Shape, out: &mut Vec<(String, f32)>) {
            match s {
                egui::Shape::Text(t) => {
                    out.push((t.galley.text().to_string(), t.galley.size().y));
                }
                egui::Shape::Vec(v) => v.iter().for_each(|x| walk(x, out)),
                _ => {}
            }
        }
        let mut out = vec![];
        shapes.iter().for_each(|c| walk(&c.shape, &mut out));
        out
    }

    /// Invariant 1: the panel title paints in a taller text rect than body
    /// text in the SAME frame. Pure measurement of painted galleys plus
    /// literal strings — no symbol from the title styling, so this same
    /// body runs on the base commit, where every line box is 15 px and
    /// the comparison fails.
    #[test]
    fn panel_titles_render_larger_than_body_text() {
        const TITLES: [&str; 5] = ["v cpu", "v gpu", "v mem", "v net", "v disk"];
        // Body lines painted by the meters/tables: monospace, unchanged.
        const BODY: [&str; 3] = ["C0", "Used", "nvme0n1"];
        for (w, h) in [(960.0, 1040.0), (1920.0, 1080.0)] {
            let mut app = App::with(Config::default(), Some("t".into()), TokenSource::Env, None);
            app.onboard = None;
            fake_state(&app, client::now_ms());
            let ctx = egui::Context::default();
            style(&ctx);
            let boxes = line_boxes(&frame(&ctx, &mut app, w, h, vec![]));
            let height = |prefix: &str| -> f32 {
                boxes
                    .iter()
                    .find(|(t, _)| t.starts_with(prefix))
                    .unwrap_or_else(|| panic!("{w}x{h}: no rendered text starting {prefix:?}"))
                    .1
            };
            for body in BODY {
                let body_h = height(body);
                for title in TITLES {
                    let title_h = height(title);
                    assert!(
                        title_h >= body_h + 1.0,
                        "{w}x{h}: title {title:?} line box {title_h} must be taller than body {body:?} line box {body_h}"
                    );
                }
            }
        }
    }

    /// Invariant 4: the title is still the click target for collapse, in
    /// both directions, and the collapsed header still shows the `> `
    /// glyph plus the model the parent card put there.
    #[test]
    fn title_click_still_toggles_panel() {
        let mut app = App::with(Config::default(), Some("t".into()), TokenSource::Env, None);
        app.onboard = None;
        fake_state(&app, client::now_ms());
        let ctx = egui::Context::default();
        style(&ctx);
        let (w, h) = (1920.0, 1080.0);
        let s0 = frame(&ctx, &mut app, w, h, vec![]);
        // Aim inside the title word itself (not the model tail), so the
        // assertion is about the title being clickable.
        let (text, rect) = text_rects(&s0)
            .into_iter()
            .find(|(s, _)| s.starts_with("v cpu"))
            .expect("cpu title");
        assert!(
            text.contains("i7-9750H"),
            "title carries the model: {text:?}"
        );
        let target = egui::pos2(rect.left() + 12.0, rect.center().y);

        let click = |ctx: &egui::Context, app: &mut App| {
            let btn = |pressed: bool| egui::Event::PointerButton {
                pos: target,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: Default::default(),
            };
            frame(ctx, app, w, h, vec![egui::Event::PointerMoved(target)]);
            frame(ctx, app, w, h, vec![btn(true)]);
            frame(ctx, app, w, h, vec![btn(false)]);
            frame(ctx, app, w, h, vec![])
        };
        let s = click(&ctx, &mut app);
        assert!(
            kind_collapsed(&app.cfg, store::ModuleKind::Cpu),
            "clicking the title must collapse the cpu panel"
        );
        let t = texts(&s);
        let h_text = header_text(&t, "cpu").expect("collapsed cpu title");
        assert!(
            h_text.starts_with("> cpu") && h_text.contains("i7-9750H"),
            "collapsed title keeps the > glyph and the model: {h_text:?}"
        );
        let s = click(&ctx, &mut app);
        assert!(
            !kind_collapsed(&app.cfg, store::ModuleKind::Cpu),
            "a second title click must expand it again"
        );
        let t = texts(&s);
        let h_text = header_text(&t, "cpu").expect("expanded cpu title");
        assert!(
            h_text.starts_with("v cpu") && h_text.contains("i7-9750H"),
            "expanded again, model still visible: {h_text:?}"
        );
    }

    /// Invariant 4: the title still shows the pointing-hand cursor on hover,
    /// so the header reads as clickable. Reads the frame's platform output.
    #[test]
    fn title_hover_still_shows_the_pointer_cursor() {
        let mut app = App::with(Config::default(), Some("t".into()), TokenSource::Env, None);
        app.onboard = None;
        fake_state(&app, client::now_ms());
        let ctx = egui::Context::default();
        style(&ctx);
        let (w, h) = (960.0, 1040.0);
        let shapes = frame(&ctx, &mut app, w, h, vec![]);
        let (_, title) = text_rects(&shapes)
            .into_iter()
            .find(|(s, _)| s.starts_with("v cpu"))
            .expect("cpu title");
        let target = egui::pos2(title.left() + 10.0, title.center().y);
        let mut icon = egui::CursorIcon::Default;
        for _ in 0..3 {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(w, h),
                )),
                focused: true,
                events: vec![egui::Event::PointerMoved(target)],
                ..Default::default()
            };
            let mut out = ctx.run_ui(input, |ui| app.draw(ui));
            out.textures_delta.clear();
            icon = out.platform_output.cursor_icon;
        }
        assert_eq!(
            icon,
            egui::CursorIcon::PointingHand,
            "hovering a panel title must show the pointing hand"
        );
    }

    /// Invariant 2: the title row carries a rule that reads as a section
    /// boundary without colour — an ACCENT hairline over a LINE hairline,
    /// both from the existing palette.
    #[test]
    fn title_row_draws_a_palette_rule() {
        let mut app = App::with(Config::default(), Some("t".into()), TokenSource::Env, None);
        app.onboard = None;
        fake_state(&app, client::now_ms());
        let ctx = egui::Context::default();
        style(&ctx);
        let shapes = frame(&ctx, &mut app, 960.0, 1040.0, vec![]);
        let (_, title) = text_rects(&shapes)
            .into_iter()
            .find(|(s, _)| s.starts_with("v cpu"))
            .expect("cpu title");
        let fills = fill_rects(&shapes);
        let under = |color: Color32, want_h: f32| -> bool {
            fills.iter().any(|(r, c)| {
                *c == color
                    && (r.height() - want_h).abs() < 0.01
                    && r.top() >= title.bottom() - 0.5
                    // Title text is centred in its 24px allocation now
                    // (A-12), so the rule sits up to ~4px below the text.
                    && r.top() <= title.bottom() + 4.5
                    && r.left() <= title.left() + 0.5
                    && r.width() > 20.0
            })
        };
        assert!(
            under(w::line(), w::TITLE_RULE),
            "missing LINE rule under the title: {fills:?}"
        );
        assert!(
            under(w::accent(), 1.0),
            "missing ACCENT hairline under the title"
        );
    }

    /// Invariant 3: the header row grew by at most 6 pt. Measured where it
    /// costs the layout something — the distance from the top of the title to
    /// the first line of the panel body below it, which is exactly what pushes
    /// siblings down in the scroll view. `HEADER_BEFORE` is that distance on
    /// the parent commit (f0125ed), taken by the base control run. The 4pt
    /// card budget became 6pt when A-12 floored title allocations at 24px
    /// (measured growth 5.5pt).
    #[test]
    fn title_row_grows_by_at_most_four_points() {
        // The card's budget (raised from 4pt for the A-12 floor).
        const HEADER_GROWTH_BUDGET: f32 = 6.0;
        // Parent commit (f0125ed) at 960x1040: title top 52.0, first body
        // line top 75.5 -> 23.5 pt from title top to body top.
        const HEADER_BEFORE: f32 = 23.5;
        let mut app = App::with(Config::default(), Some("t".into()), TokenSource::Env, None);
        app.onboard = None;
        fake_state(&app, client::now_ms());
        let ctx = egui::Context::default();
        style(&ctx);
        let shapes = frame(&ctx, &mut app, 960.0, 1040.0, vec![]);
        let (title_text, title) = text_rects(&shapes)
            .into_iter()
            .find(|(s, _)| s.starts_with("v cpu"))
            .expect("cpu title");
        assert!(
            title_text.contains("i7-9750H"),
            "title carries the model: {title_text:?}"
        );
        // The first line of the cpu body: the total-usage readout.
        let body_top = text_rects(&shapes)
            .iter()
            .find(|(s, r)| s.trim_start().starts_with("69.0%") && r.top() > title.bottom() - 1.0)
            .map(|(_, r)| r.top())
            .expect("the first cpu body line");
        let after = body_top - title.top();
        assert!(
            after - HEADER_BEFORE <= HEADER_GROWTH_BUDGET,
            "header row grew {} pt (was {HEADER_BEFORE}, now {after}); budget {HEADER_GROWTH_BUDGET}",
            after - HEADER_BEFORE
        );
    }

    /// An over-long model elides with `…` on one row at the minimum width and
    /// does not grow the header row.
    #[test]
    fn long_model_elides_without_growing_the_header() {
        // Longer than the 640 px header can hold (a plain `~90 char` model
        // still fits there), so elision is genuinely exercised.
        const LONG: &str = "Intel(R) Xeon(R) Platinum 8480C CPU @ 2.00GHz \
(preproduction qualification sample, 2 sockets, microcode 0x2b000590, all-core turbo 3.80GHz)";
        let mut cfg = Config::default();
        set_kind_collapsed(&mut cfg, store::ModuleKind::Cpu, true);
        set_kind_collapsed(&mut cfg, store::ModuleKind::Gpu, true);
        let mut app = App::with(cfg, Some("t".into()), TokenSource::Env, None);
        fake_state(&app, client::now_ms());
        app.shared()
            .lock()
            .unwrap()
            .metrics
            .as_mut()
            .unwrap()
            .cpu_model = Some(LONG.into());

        let ctx = egui::Context::default();
        style(&ctx);
        let (w, h) = (640.0, 520.0);
        // The rendered rows, not the layout job's source text: elision bends
        // the last row, and `Galley::text()` still returns the full job text.
        let header = |shapes: &[egui::epaint::ClippedShape]| -> (Vec<String>, f32) {
            fn walk(s: &egui::Shape, out: &mut Vec<(String, Vec<(String, f32)>)>) {
                match s {
                    egui::Shape::Text(t) => out.push((
                        t.galley.text().to_string(),
                        t.galley.rows.iter().map(|r| (r.text(), r.size.y)).collect(),
                    )),
                    egui::Shape::Vec(v) => v.iter().for_each(|x| walk(x, out)),
                    _ => {}
                }
            }
            let mut all = vec![];
            shapes.iter().for_each(|c| walk(&c.shape, &mut all));
            let (_, rows) = all
                .into_iter()
                .find(|(job, _)| job.starts_with("> cpu"))
                .unwrap_or_else(|| panic!("cpu header missing"));
            let height = rows.iter().map(|(_, h)| *h).sum::<f32>();
            (rows.into_iter().map(|(t, _)| t).collect(), height)
        };

        let (rows, height) = header(&frame(&ctx, &mut app, w, h, vec![]));
        assert_eq!(rows.len(), 1, "header must stay one row: {rows:?}");
        assert!(
            rows[0].ends_with('…'),
            "over-long model must elide: {:?}",
            rows[0]
        );

        // Row height is the plain label's row height: the model does not grow
        // it, so siblings below the header never shift at the minimum size.
        app.shared()
            .lock()
            .unwrap()
            .metrics
            .as_mut()
            .unwrap()
            .cpu_model = None;
        let (bare, bare_height) = header(&frame(&ctx, &mut app, w, h, vec![]));
        assert_eq!(bare, vec!["> cpu".to_string()]);
        assert!(
            (height - bare_height).abs() < 0.5,
            "header row grew: {bare_height} -> {height}"
        );
    }

    #[test]
    fn gpu_panel_hidden_without_gpu() {
        let mut app = App::with(Config::default(), Some("t".into()), TokenSource::Env, None);
        fake_state(&app, client::now_ms());
        app.shared().lock().unwrap().metrics.as_mut().unwrap().gpus = None;
        let t = render(&mut app, 960.0, 1000.0);
        assert!(!t.iter().any(|x| x.contains("VRAM")), "{t:?}");
        assert!(!t.iter().any(|x| x.contains("GTX 1650")), "{t:?}");
    }

    /// Multi-GPU: two identical-model GPUs render as separate G0/G1 rows
    /// (labelled by wire `index`, not row position) with separate history
    /// rings. Seeded with fresh `Event::Metrics` samples on top of
    /// `fake_state` (whose single-GPU default must not change: every
    /// screenshot fixture depends on it).
    #[test]
    fn gpu_panel_shows_two_identical_gpus_by_index() {
        let mut app = App::with(Config::default(), Some("t".into()), TokenSource::Env, None);
        fake_state(&app, client::now_ms());
        {
            let shared = app.shared();
            let mut s = shared.lock().unwrap();
            let base = s.metrics.clone().expect("fake_state seeded metrics");
            let t0 = base.sampled_at_ms;
            for (step, (u0, u1)) in [(1u64, (11u32, 88u32)), (2, (12, 89))].into_iter() {
                let mut m = base.clone();
                m.sampled_at_ms = t0 + step * 1_000;
                m.gpus = Some(vec![
                    GpuMetrics {
                        name: "NVIDIA GeForce RTX 4070".into(),
                        utilization_gpu_pct: u0,
                        mem_used_bytes: 1 << 30,
                        mem_total_bytes: 4 << 30,
                        temperature_c: Some(40.0),
                        index: 0,
                    },
                    GpuMetrics {
                        name: "NVIDIA GeForce RTX 4070".into(),
                        utilization_gpu_pct: u1,
                        mem_used_bytes: 3 << 30,
                        mem_total_bytes: 4 << 30,
                        temperature_c: Some(70.0),
                        index: 1,
                    },
                ]);
                let recv_ms = m.sampled_at_ms + 10;
                s.apply(Event::Metrics { recv_ms, m }, recv_ms);
            }
            // Rings are keyed `"{index}:{name}"` (the GUI's lookup key), so
            // each graph draws only its own device's points.
            assert_eq!(s.gpu_pct["0:NVIDIA GeForce RTX 4070"].len(), 2);
            assert_eq!(s.gpu_pct["1:NVIDIA GeForce RTX 4070"].len(), 2);
            assert_eq!(
                s.gpu_pct["0:NVIDIA GeForce RTX 4070"]
                    .iter()
                    .map(|p| p.1)
                    .collect::<Vec<_>>(),
                vec![11.0, 12.0]
            );
            assert_eq!(
                s.gpu_pct["1:NVIDIA GeForce RTX 4070"]
                    .iter()
                    .map(|p| p.1)
                    .collect::<Vec<_>>(),
                vec![88.0, 89.0]
            );
        }
        let t = render(&mut app, 960.0, 1000.0);
        assert!(t.iter().any(|x| x.contains("G0")), "{t:?}");
        assert!(t.iter().any(|x| x.contains("G1")), "{t:?}");
        assert!(t.iter().any(|x| x.contains("RTX 4070")), "{t:?}");
        assert!(t.iter().any(|x| x.contains("12%")), "{t:?}");
        assert!(t.iter().any(|x| x.contains("89%")), "{t:?}");
    }

    #[test]
    fn filter_and_stale_and_down() {
        let mut app = App::with(Config::default(), Some("t".into()), TokenSource::Env, None);
        let now = client::now_ms();
        fake_state(&app, now - 5_000); // newest sample 5 s old
        set_process_filter(&mut app.cfg, "ROOT");
        // Pin the age so the badge is STALE regardless of when this frame runs.
        let t = render_age(&mut app, 960.0, 1000.0, vec![], Some(5_000));
        assert!(t.iter().any(|x| x.contains(" STALE ")), "{t:?}");
        assert!(t.iter().any(|x| x == "133 of 401"));
        app.shared().lock().unwrap().apply(
            Event::Disconnected {
                reason: "connect timed out".into(),
                retry_in: Duration::from_secs(2),
            },
            now,
        );
        let t = render(&mut app, 960.0, 1000.0);
        assert!(t.iter().any(|x| x.contains(" DOWN ")));
        assert!(
            t.iter()
                .any(|x| x.contains("connect timed out; retry 2.0s"))
        );
    }

    #[test]
    fn keyboard_selection_moves_in_filtered_order() {
        fn proc(pid: u32) -> Process {
            Process {
                pid,
                name: format!("p{pid}"),
                cpu_usage: 0.0,
                mem_bytes: 0,
                user: "svc-user".into(),
                state: "Sleeping".into(),
                start_time_ms: 1,
                cgroup: String::new(),
                io_read_bps: None,
                io_write_bps: None,
                gpu: Vec::new(),
            }
        }
        let rows = vec![proc(10), proc(20), proc(30)];
        let idx = vec![0, 1, 2];
        assert_eq!(move_selection(&rows, &idx, None, false), Some(10));
        assert_eq!(move_selection(&rows, &idx, None, true), Some(30));
        assert_eq!(move_selection(&rows, &idx, Some(10), false), Some(20));
        assert_eq!(move_selection(&rows, &idx, Some(10), true), Some(10));
        assert_eq!(move_selection(&rows, &idx, Some(30), false), Some(30));
        assert_eq!(move_selection(&rows, &idx, Some(30), true), Some(20));
        assert_eq!(move_selection(&rows, &[], Some(10), false), None);
        // Filtered subset (e.g. only 20 and 30 survive the filter).
        let idx2 = vec![1, 2];
        assert_eq!(move_selection(&rows, &idx2, Some(20), false), Some(30));
        assert_eq!(move_selection(&rows, &idx2, Some(10), false), Some(20));
    }

    #[test]
    fn gap_bands_map_sample_time_to_slots() {
        let times = vec![1_000, 2_000, 5_000, 6_000];
        assert_eq!(gap_bands(&times, &[(2_000, 5_000)], 4), vec![(1, 3)]);
        // A gap entirely outside the window is not drawn across the graph.
        assert!(gap_bands(&times, &[(100, 500)], 4).is_empty());
        assert!(gap_bands(&[], &[(2_000, 5_000)], 4).is_empty());
    }

    #[test]
    fn pinned_row_moves_to_front_and_survives_reused_pid() {
        fn proc(pid: u32, start: u64) -> Process {
            Process {
                pid,
                name: format!("p{pid}"),
                cpu_usage: 0.0,
                mem_bytes: 0,
                user: "svc-user".into(),
                state: "Sleeping".into(),
                start_time_ms: start,
                cgroup: String::new(),
                io_read_bps: None,
                io_write_bps: None,
                gpu: Vec::new(),
            }
        }
        let rows = vec![proc(10, 100), proc(20, 200), proc(30, 300)];
        let idx = vec![0, 1, 2];
        assert_eq!(
            pinned_first(&rows, idx.clone(), Some((20, 200))),
            vec![1, 0, 2]
        );
        // Same pid, different start: that is a different process, so the pin
        // must not attach to it.
        assert_eq!(
            pinned_first(&rows, idx.clone(), Some((20, 999))),
            vec![0, 1, 2]
        );
        assert_eq!(pinned_first(&rows, idx.clone(), None), vec![0, 1, 2]);
        // A filtered subset keeps its other rows in their existing order.
        assert_eq!(pinned_first(&rows, vec![2, 0], Some((30, 300))), vec![2, 0]);
    }

    #[test]
    fn pinned_row_renders_first_while_sort_stays_unchanged() {
        let ctx = egui::Context::default();
        style(&ctx);
        let mut app = App::with(Config::default(), Some("t".into()), TokenSource::Env, None);
        app.onboard = None;
        let now = client::now_ms();
        fake_state(&app, now);
        // Default sort is CPU desc, so 4242 would be first without the pin.
        app.pinned = Some((7, 1_700_000_000_000 + 7));
        let shapes = frame(&ctx, &mut app, 960.0, 1040.0, vec![]);
        let rows = table_rows(&shapes, true);
        assert_eq!(rows.first().map(|r| r.0.as_str()), Some("7"), "{rows:?}");
        assert!(rows.iter().any(|r| r.0 == "4242"));
    }

    #[test]
    fn workload_display_prefers_resolved_container_names() {
        use ebbtop_core::wire::{ContainerLabel, ContainerLabels};
        let en = Locale::English;
        let mut st = State::default();
        // No label map at all: an agent that predates the call, or a host with
        // no container runtime. Today's label, and no hover to explain.
        assert_eq!(
            workload_display("libpod-abcdef123456", &st, en),
            ("libpod-abcdef123456".to_string(), String::new())
        );
        assert_eq!(workload_display("", &st, en).0, "(host)");
        assert_eq!(workload_display("atlas-db.service", &st, en).0, "atlas-db");

        let mut labels = ContainerLabels::default();
        labels.labels.insert(
            "abcdef123456".into(),
            ContainerLabel {
                name: "web".into(),
                image: "nginx:latest".into(),
                created: 1_700_000_000,
            },
        );
        st.apply(
            ebbtop_core::client::Event::ContainerLabels { labels, recv_ms: 0 },
            0,
        );
        assert_eq!(
            workload_display("libpod-abcdef123456", &st, en),
            (
                "web".to_string(),
                "abcdef123456 (nginx:latest) · created 2023-11-14".to_string()
            )
        );
        // A unit key is never a container, whatever the label map holds.
        assert_eq!(
            workload_display("atlas-db.service", &st, en),
            ("atlas-db".to_string(), String::new())
        );
        assert_eq!(workload_display("", &st, en).0, "(host)");
    }

    /// A container the agent did answer for, but which is no longer in the
    /// label map (it exited between samples), keeps its id and says why: it
    /// must not read as a container literally named `libpod-…`.
    #[test]
    fn an_unresolved_container_says_so_instead_of_inventing_a_name() {
        use ebbtop_core::wire::{ContainerLabel, ContainerLabels};
        let en = Locale::English;
        let mut st = State::default();
        let mut labels = ContainerLabels::default();
        labels.labels.insert(
            "111111111111".into(),
            ContainerLabel {
                name: "postgres".into(),
                image: String::new(),
                created: 0,
            },
        );
        st.apply(
            ebbtop_core::client::Event::ContainerLabels { labels, recv_ms: 0 },
            0,
        );
        let (label, hover) = workload_display("libpod-deadbeefdead", &st, en);
        assert_eq!(label, "libpod-deadbeefdead");
        assert!(
            hover.contains("deadbeefdead") && hover.contains("not resolved"),
            "{hover}"
        );
        // An image-less label still names the container, with the id alone as
        // the hover rather than an empty bracket pair.
        assert_eq!(
            workload_display("libpod-111111111111", &st, en),
            ("postgres".to_string(), "111111111111".to_string())
        );
    }

    #[test]
    fn the_detail_fact_omits_the_host_group_and_names_a_container() {
        use ebbtop_core::wire::{ContainerLabel, ContainerLabels};
        let en = Locale::English;
        let mut st = State::default();
        let mut labels = ContainerLabels::default();
        labels.labels.insert(
            "abcdef123456".into(),
            ContainerLabel {
                name: "web".into(),
                image: "nginx:latest".into(),
                created: 0,
            },
        );
        st.apply(
            ebbtop_core::client::Event::ContainerLabels { labels, recv_ms: 0 },
            0,
        );
        // A host-only process gets no workload token: the pane already shows
        // the hostname, so "(host)" there would be noise. The host group is the
        // empty key (`workload_key` maps `/`, an absent or an unrecognized
        // cgroup to ""), while `/init.scope` is PID 1's own scope — a real
        // group the pane and both tables draw as `init.scope`, so it names one.
        assert_eq!(workload_fact("", &st, en), None);
        assert_eq!(workload_fact("/", &st, en), None);
        assert_eq!(
            workload_fact("/init.scope", &st, en).map(|(l, _)| l),
            Some("init.scope".to_string())
        );
        assert_eq!(
            workload_fact(
                "/user.slice/user-1000.slice/user@1000.service/user.slice/libpod-abcdef123456.scope/container",
                &st,
                en
            )
            .map(|(l, _)| l),
            Some("web".to_string())
        );
        assert_eq!(
            workload_fact(
                "/user.slice/user-1000.slice/user@1000.service/app.slice/atlas-db.service/libpod-payload-abcdef123456",
                &st,
                en
            )
            .map(|(l, _)| l),
            Some("atlas-db".to_string())
        );
    }

    #[test]
    fn missing_token_shows_connection_dialog_without_secret() {
        let mut app = App::with(Config::default(), None, TokenSource::Missing, None);
        app.settings_open = true;
        app.token_edit = "supersecret".into();
        let t = render(&mut app, 960.0, 1000.0);
        assert!(t.iter().any(|x| x.contains("no token saved")));
        assert!(
            !t.iter().any(|x| x.contains("supersecret")),
            "password field leaked"
        );
    }

    /// A migrated legacy single-`url` config whose token is not found under the
    /// source's name must not look like a working install: the Connection tab
    /// says `no token saved`, states the location as missing, and its token
    /// field offers to take a token ("paste the agent token") rather than
    /// claiming there is a saved one to keep. The URL itself still shows, so
    /// the user can see which host needs the one-time re-pair.
    #[test]
    fn migrated_legacy_source_without_token_says_so_and_offers_a_paste() {
        let (_, dir) = isolated_state("legacy-no-token");
        let cfg = store::parse_config(r#"{"url":"ws://10.0.0.9:45976/ws"}"#);
        assert_eq!(cfg.sources[0].name, "10.0.0.9");
        // Loading by the migrated source's name finds nothing: this is the
        // real lookup the app performs, not a stubbed one.
        assert_eq!(
            store::load_token_for(&cfg.sources[0].name).0.as_deref(),
            None
        );
        let mut app = App::with(cfg, None, TokenSource::Missing, None);
        app.settings_open = true;
        app.settings_tab = SettingsTab::Connection;
        app.url_edit = "ws://10.0.0.9:45976/ws".into();
        let t = render(&mut app, 960.0, 1000.0);
        let joined = t.join("\n");
        assert!(
            t.iter().any(|x| x.contains("no token saved")),
            "missing state not shown: {joined}"
        );
        assert!(
            t.iter().any(|x| x.contains("paste the agent token")),
            "field does not offer a paste: {joined}"
        );
        assert!(
            !t.iter().any(|x| x.contains("leave empty to keep")),
            "field promises a saved token that is not there: {joined}"
        );
        assert!(
            t.iter().any(|x| x.contains("10.0.0.9")),
            "migrated host not shown: {joined}"
        );
        clear_isolated_state(&dir);
    }

    fn two_source_cfg() -> Config {
        Config {
            sources: vec![
                store::Source {
                    name: "host-lab".into(),
                    url: "ws://10.0.0.1:1/ws".into(),
                    ..Default::default()
                },
                store::Source {
                    name: "lab".into(),
                    url: "ws://10.0.0.2:1/ws".into(),
                    ..Default::default()
                },
            ],
            active: 1,
            ..Config::default()
        }
    }

    #[test]
    fn picker_switch_applies_after_draw_lock_without_deadlock() {
        // Desktop repro: the status-bar picker runs inside draw() while the
        // shared-state lock is held. Switching inline re-locked the
        // non-reentrant mutex on the same thread and wedged the UI with no
        // panic and no log (desktop log showed "picker pick=" with no
        // "picker switched"). The picker now only records pending_source;
        // draw() applies it after drop(st).
        let dir = std::env::temp_dir().join(format!("ebbtop-picker-test-{}", std::process::id()));
        // SAFETY: test-only; no other test in this binary touches these
        // dirs through save/append paths concurrently (store tests use
        // explicit temp paths and only assert path shapes).
        unsafe {
            std::env::set_var("XDG_CONFIG_HOME", &dir);
            std::env::set_var("XDG_DATA_HOME", &dir);
        }
        let mut cfg = two_source_cfg();
        cfg.active = 0;
        let rt = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .expect("test runtime");
        let mut app = App::with(cfg, Some("t".into()), TokenSource::Env, Some(rt));
        fake_state(&app, client::now_ms());
        app.selected = Some(101);
        let t = render(&mut app, 1920.0, 1080.0);
        assert!(t.iter().any(|x| x.contains("401 of 401")), "{t:?}");
        // What draw() holds across the status bar, and what the picker does.
        // These lines must complete without the shared-state lock: the old
        // code called use_active_source here and blocked forever.
        let shared = app.shared();
        let _held = shared.lock().unwrap();
        assert!(
            shared.try_lock().is_err(),
            "precondition: draw holds the lock"
        );
        app.pending_source = Some(1);
        drop(_held);
        // draw()'s post-drop apply, verbatim.
        let ctx = egui::Context::default();
        if let Some(i) = app.pending_source.take() {
            app.cfg.active = i;
            let _ = store::save_config(&app.cfg);
            app.use_active_source(&ctx);
        }
        assert_eq!(app.cfg.active, 1);
        let t = render(&mut app, 1920.0, 1080.0);
        assert!(t.iter().any(|x| x.contains("waiting for data")), "{t:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn settings_defaults_to_connection_tab() {
        let app = App::with(Config::default(), None, TokenSource::Missing, None);
        assert_eq!(app.settings_tab, SettingsTab::Connection);
    }

    #[test]
    fn settings_shows_sources_and_display_tabs() {
        let mut app = App::with(Config::default(), None, TokenSource::Missing, None);
        app.settings_open = true;
        let t = render(&mut app, 960.0, 1000.0);
        assert!(
            t.iter().any(|x| x.contains("Sources")),
            "sources tab missing: {t:?}"
        );
        assert!(
            t.iter().any(|x| x.contains("Display")),
            "display tab missing: {t:?}"
        );
    }

    /// Spin a locally injected check to completion without touching the
    /// network, so render tests never spawn the real GitHub fetch.
    #[cfg(not(feature = "store"))]
    fn settle_update(app: &mut App) {
        for _ in 0..500 {
            if app.update.poll() {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        panic!("update check thread did not report");
    }

    #[cfg(not(feature = "store"))]
    #[test]
    fn updates_tab_offers_manual_check() {
        let mut app = App::with(Config::default(), Some("t".into()), TokenSource::Env, None);
        app.settings_open = true;
        app.settings_tab = SettingsTab::Updates;
        let t = render(&mut app, 960.0, 1000.0);
        assert!(
            t.iter().any(|x| x.contains("Updates")),
            "updates tab missing: {t:?}"
        );
        assert!(
            t.iter().any(|x| x.contains("Check for updates")),
            "manual check missing: {t:?}"
        );
        assert!(
            t.iter().any(|x| x.contains(version::current_version())),
            "current version missing: {t:?}"
        );
    }

    /// Store builds have no updater at all (`--features store`): the Updates
    /// tab, its manual check, the status-bar update note and the update
    /// dialog are compiled out. Everything else still renders, and the
    /// version is still reported by About/support.
    #[cfg(feature = "store")]
    #[test]
    fn store_build_renders_no_update_ui() {
        let has = |t: &[String], s: &str| t.iter().any(|x| x.contains(s));
        let app = App::with(Config::default(), Some("t".into()), TokenSource::Env, None);
        let mut app = app;
        app.onboard = None;
        fake_state(&app, client::now_ms());
        // Settings: the three real tabs, and no Updates tab to open.
        app.settings_open = true;
        let t = render(&mut app, 960.0, 1000.0);
        for tab in ["Sources", "Display", "Connection"] {
            assert!(has(&t, tab), "store build lost the {tab} tab: {t:?}");
        }
        for banned in [
            "Updates",
            "Check for updates",
            "never checked",
            "update check",
            "Update available",
            "Download update",
            "Restart to update",
            // No bare "update " ban: the behind-host notice deliberately
            // remains in Store builds (no downloader, so it shows the
            // notice and the pinned command), and its `--update` flag
            // would trip a substring ban that is really aimed at the
            // updater UI banned above.
        ] {
            assert!(!has(&t, banned), "store build rendered {banned:?}: {t:?}");
        }
        // The dashboard and its status bar carry no update line.
        app.settings_open = false;
        let t = render(&mut app, 960.0, 1040.0);
        assert!(has(&t, " LIVE "), "dashboard still renders: {t:?}");
        for banned in ["Update", "Later"] {
            assert!(
                !t.iter().any(|x| x == banned || x.contains(banned)),
                "store build rendered {banned:?}: {t:?}"
            );
        }
        // About/support still reports this build's version.
        let s = app.support_summary_text();
        assert!(
            s.contains(&format!("version: {}", version::current_version())),
            "version missing from support summary:\n{s}"
        );
    }

    #[cfg(not(feature = "store"))]
    #[test]
    fn available_update_prompts_with_version() {
        let mut app = App::with(Config::default(), Some("t".into()), TokenSource::Env, None);
        app.update.start(|| Ok("v99.7.0".into()));
        settle_update(&mut app);
        // The frame pops the dialog on its own; no manual open needed.
        let t = render(&mut app, 960.0, 1000.0);
        assert!(
            t.iter().any(|x| x.contains("v99.7.0")),
            "new version missing: {t:?}"
        );
        assert!(
            t.iter().any(|x| x.contains("Download update")),
            "accept missing: {t:?}"
        );
        assert!(
            t.iter().any(|x| x.contains("Later")),
            "decline missing: {t:?}"
        );
        assert!(
            t.iter().any(|x| x.contains("update v99.7.0 ready")),
            "status note missing: {t:?}"
        );
    }

    #[cfg(not(feature = "store"))]
    #[test]
    fn downloading_update_shows_progress() {
        let mut app = App::with(Config::default(), Some("t".into()), TokenSource::Env, None);
        app.update.test_set_status(UpdateStatus::Downloading {
            version: "v9.9.9".into(),
            done: 3_000_000,
        });
        app.update_open = true;
        let t = render(&mut app, 960.0, 1000.0);
        assert!(
            t.iter().any(|x| x.contains("Downloading")),
            "progress missing: {t:?}"
        );
        assert!(
            t.iter().any(|x| x.contains("v9.9.9")),
            "version missing: {t:?}"
        );
        assert!(
            !t.iter().any(|x| x.contains("Restart to update")),
            "no restart while downloading: {t:?}"
        );
    }

    #[cfg(not(feature = "store"))]
    #[test]
    fn ready_update_offers_restart() {
        let mut app = App::with(Config::default(), Some("t".into()), TokenSource::Env, None);
        app.update.test_set_status(UpdateStatus::Ready {
            version: "v9.9.9".into(),
            path: std::path::PathBuf::from("/tmp/ebbtop-update-v9.9.9-pkg"),
        });
        app.update_open = true;
        let t = render(&mut app, 960.0, 1000.0);
        assert!(
            t.iter().any(|x| x.contains("Restart to update")),
            "restart missing: {t:?}"
        );
        assert!(
            t.iter().any(|x| x.contains("v9.9.9")),
            "version missing: {t:?}"
        );
    }

    #[cfg(not(feature = "store"))]
    #[test]
    fn failed_check_shows_quiet_note_and_runs_as_before() {
        let mut app = App::with(Config::default(), Some("t".into()), TokenSource::Env, None);
        fake_state(&app, client::now_ms());
        app.update.start(|| Err("offline".into()));
        settle_update(&mut app);
        let t = render(&mut app, 960.0, 1000.0);
        assert!(
            t.iter().any(|x| x.contains("update check failed")),
            "quiet note missing: {t:?}"
        );
        assert!(
            t.iter().any(|x| x.contains(" LIVE ")),
            "app should run as before: {t:?}"
        );
        assert!(
            !t.iter().any(|x| x.contains("Download update")),
            "no dialog on failure: {t:?}"
        );
    }

    #[test]
    fn sources_tab_lists_sources() {
        let mut app = App::with(two_source_cfg(), Some("t".into()), TokenSource::Env, None);
        app.settings_open = true;
        app.settings_tab = SettingsTab::Sources;
        let t = render(&mut app, 960.0, 1000.0);
        for s in [
            "host-lab",
            "lab",
            "ws://10.0.0.1:1/ws",
            "ws://10.0.0.2:1/ws",
            "Test",
        ] {
            assert!(t.iter().any(|x| x.contains(s)), "{s} missing: {t:?}");
        }
        assert!(
            !t.iter().any(|x| x.contains("Top height")),
            "display controls leak: {t:?}"
        );
    }

    #[test]
    fn settings_shows_the_configured_hosts_agent_version() {
        let mut app = App::with(two_source_cfg(), Some("t".into()), TokenSource::Env, None);
        fake_state(&app, client::now_ms()); // fixture reports agent 0.6.0
        app.settings_open = true;
        app.settings_tab = SettingsTab::Connection;
        let t = render(&mut app, 960.0, 1000.0);
        assert!(
            t.iter().any(|x| x.contains("Agent version")),
            "no agent version row: {t:?}"
        );
        assert!(
            t.iter().any(|x| x.contains("v0.6.0")),
            "configured host version missing: {t:?}"
        );
    }

    #[test]
    fn sources_entry_shows_the_configured_hosts_agent_version() {
        // Acceptance: a configured host shows its agent version in Settings
        // and in the source entry, without running discovery.
        let mut app = App::with(two_source_cfg(), Some("t".into()), TokenSource::Env, None);
        fake_state(&app, client::now_ms()); // fixture reports agent 0.6.0
        // The status bar behind the window already carries one run, so the
        // row is measured as the delta the Sources tab adds.
        let closed = render(&mut app, 960.0, 1000.0)
            .iter()
            .filter(|x| x.contains("v0.6.0"))
            .count();
        app.settings_open = true;
        app.settings_tab = SettingsTab::Sources;
        let t = render(&mut app, 960.0, 1000.0);
        let open = t.iter().filter(|x| x.contains("v0.6.0")).count();
        assert_eq!(
            open,
            closed + 1,
            "the active source row must carry the agent version exactly once: {t:?}"
        );
        // Nothing in the tab paints the ready word for the inactive source.
        assert!(
            !t.iter().any(|x| x.contains("unknown")),
            "an inactive source must not claim a version: {t:?}"
        );
    }

    #[test]
    fn source_row_version_chip_does_not_collide_with_its_controls() {
        // The version chip is appended to the row, before Test/Remove. It must
        // not overlap them, and it must not push the row wider than the
        // settings window's own content width. Measured as painted rects so a
        // layout change that hides the collision cannot pass.
        let mut app = App::with(two_source_cfg(), Some("t".into()), TokenSource::Env, None);
        fake_state(&app, client::now_ms());
        app.settings_open = true;
        app.settings_tab = SettingsTab::Sources;
        let ctx = egui::Context::default();
        style(&ctx);
        let (w, h) = (960.0f32, 1000.0f32);
        // The window lays itself out on its first frame; measure the second.
        frame(&ctx, &mut app, w, h, vec![]);
        let shapes = frame(&ctx, &mut app, w, h, vec![]);
        let rects: Vec<(String, egui::Rect)> = text_rects(&shapes)
            .into_iter()
            .filter(|(_, r)| r.left().is_finite() && r.right().is_finite())
            .collect();
        let chip = rects
            .iter()
            .find(|(s, _)| s == "v0.6.0")
            .unwrap_or_else(|| panic!("no version chip: {:?}", texts(&shapes)))
            .1;
        for label in ["Test", "Remove"] {
            for (s, r) in rects.iter().filter(|(s, _)| s == label) {
                // Only the row that carries the chip matters: same band.
                if (r.center().y - chip.center().y).abs() > 12.0 {
                    continue;
                }
                assert!(
                    chip.right() <= r.left() + 0.5 || r.right() <= chip.left() + 0.5,
                    "{s} overlaps the version chip: chip={chip:?} {s}={r:?}"
                );
            }
        }
        // And the chip stays on screen, inside the window it belongs to.
        assert!(
            chip.left() >= 0.0 && chip.right() <= w,
            "version chip painted outside the window: {chip:?}"
        );
    }

    #[test]
    fn an_unreadable_agent_version_renders_unknown_and_raises_no_notice() {
        // An old agent sends no agent_version; a broken one can send junk.
        // Both render as the localized unknown word and never as outdated.
        for raw in [None, Some("dev".to_string()), Some("".to_string())] {
            let mut app = App::with(two_source_cfg(), Some("t".into()), TokenSource::Env, None);
            fake_state(&app, client::now_ms());
            {
                let shared = app.shared();
                let mut s = shared.lock().unwrap();
                s.metrics.as_mut().unwrap().agent_version = raw.clone();
            }
            app.settings_open = true;
            app.settings_tab = SettingsTab::Connection;
            let all = joined(&render(&mut app, 1200.0, 1000.0));
            assert!(all.contains("unknown"), "{raw:?}: no unknown word: {all}");
            assert!(
                !all.contains("behind EbbTop"),
                "{raw:?}: unreadable version raised the outdated notice: {all}"
            );
            assert!(
                !all.contains("dev"),
                "{raw:?}: raw junk leaked into the row: {all}"
            );
        }
    }

    /// Safeguard #2: after a client update/restart, a host DOWN from
    /// version skew reports no live metrics at all. The last readable
    /// version remembered for its source is then the effective one, so
    /// the outdated notice still fires instead of a plain "unknown".
    #[test]
    fn a_down_host_with_only_a_remembered_version_still_raises_the_notice() {
        let mut cfg = two_source_cfg();
        cfg.sources[cfg.active].last_agent_version = Some("0.2.8".into());
        let mut app = App::with(cfg, Some("t".into()), TokenSource::Env, None);
        {
            let shared = app.shared();
            let mut s = shared.lock().unwrap();
            s.metrics = None;
        }
        app.settings_open = true;
        app.settings_tab = SettingsTab::Connection;
        let all = joined(&render(&mut app, 1200.0, 1000.0));
        assert_eq!(app.agent_version_seen.as_deref(), Some("0.2.8"));
        assert!(
            all.contains("behind EbbTop"),
            "a DOWN host with a remembered old version raised no notice: {all}"
        );
        assert!(
            all.contains("v0.2.8"),
            "the remembered version was not shown: {all}"
        );
        // The remembered value is not rewritten by a frame with no live
        // report.
        assert_eq!(
            app.cfg
                .active_source()
                .and_then(|s| s.last_agent_version.as_deref()),
            Some("0.2.8")
        );

        // A malformed live report still wins over the remembered one and
        // is never persisted over it: unknown, quiet, remembered intact.
        let mut cfg = two_source_cfg();
        cfg.sources[cfg.active].last_agent_version = Some("0.2.8".into());
        let mut app = App::with(cfg, Some("t".into()), TokenSource::Env, None);
        fake_state(&app, client::now_ms());
        {
            let shared = app.shared();
            let mut s = shared.lock().unwrap();
            s.metrics.as_mut().unwrap().agent_version = Some("dev".to_string());
        }
        app.settings_open = true;
        app.settings_tab = SettingsTab::Connection;
        let all = joined(&render(&mut app, 1200.0, 1000.0));
        assert_eq!(app.agent_version_seen.as_deref(), Some("dev"));
        assert!(
            !all.contains("behind EbbTop"),
            "a malformed live version raised the notice over the remembered one: {all}"
        );
        assert_eq!(
            app.cfg
                .active_source()
                .and_then(|s| s.last_agent_version.as_deref()),
            Some("0.2.8"),
            "a malformed live version overwrote the remembered one"
        );
    }

    #[test]
    fn settings_flags_an_outdated_agent_and_names_the_upgrade_command() {
        let mut app = App::with(two_source_cfg(), Some("t".into()), TokenSource::Env, None);
        fake_state(&app, client::now_ms());
        // The fixture is a current agent now (0.6.0, issue #143); pin an
        // old agent explicitly, as the notice is about the version.
        app.shared()
            .lock()
            .unwrap()
            .metrics
            .as_mut()
            .unwrap()
            .agent_version = Some("0.2.8".into());
        app.settings_open = true;
        app.settings_tab = SettingsTab::Connection;
        let t = render(&mut app, 1200.0, 1000.0);
        let all = joined(&t);
        assert!(all.contains("v0.2.8"), "agent version missing: {all}");
        assert!(
            all.contains("behind EbbTop"),
            "no outdated indicator: {all}"
        );
        assert!(all.contains("--update"), "upgrade command not named: {all}");
        assert!(all.contains("Dismiss"), "notice is not dismissible: {all}");
    }

    #[test]
    fn dismiss_hides_the_outdated_agent_notice() {
        let mut app = App::with(two_source_cfg(), Some("t".into()), TokenSource::Env, None);
        fake_state(&app, client::now_ms());
        // Pin an old agent explicitly (see the previous test).
        app.shared()
            .lock()
            .unwrap()
            .metrics
            .as_mut()
            .unwrap()
            .agent_version = Some("0.2.8".into());
        app.settings_open = true;
        app.settings_tab = SettingsTab::Connection;
        let ctx = egui::Context::default();
        style(&ctx);
        let (w, h) = (1200.0f32, 1000.0f32);
        frame(&ctx, &mut app, w, h, vec![]);
        let shapes = frame(&ctx, &mut app, w, h, vec![]);
        let center = text_rects(&shapes)
            .into_iter()
            .find(|(s, _)| s == "Dismiss")
            .unwrap_or_else(|| panic!("no Dismiss control: {:?}", texts(&shapes)))
            .1
            .center();
        let btn = |pressed: bool| egui::Event::PointerButton {
            pos: center,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: Default::default(),
        };
        frame(
            &ctx,
            &mut app,
            w,
            h,
            vec![egui::Event::PointerMoved(center)],
        );
        frame(&ctx, &mut app, w, h, vec![btn(true)]);
        frame(&ctx, &mut app, w, h, vec![btn(false)]);
        // The click lands on release; the notice is hidden on the next frame.
        let after = joined(&texts(&frame(&ctx, &mut app, w, h, vec![])));
        assert!(
            !after.contains("behind EbbTop"),
            "notice survived dismissal: {after}"
        );
        // The dismissal key is the normalized label, not the raw wire string.
        assert_eq!(app.cfg.agent_update_dismissed, "v0.2.8");
    }

    // ------------------------------------------- pushed upgrade (0.5.1) ---

    /// A host that reports `agent_version`/`arch` as a 0.5.1 host would (the
    /// first release with the upgrade endpoint), and an updater that has
    /// fetched `target`.
    #[cfg(not(feature = "store"))]
    fn pushable_app(target: &str) -> App {
        let mut app = App::with(two_source_cfg(), Some("t".into()), TokenSource::Env, None);
        // Bind the mirrored state and the push machine to the selected source,
        // exactly as `start_client` does on a real session start.
        app.bind_observations();
        fake_state(&app, client::now_ms());
        app.update.test_set_status(UpdateStatus::UpToDate {
            version: target.into(),
        });
        app.absorb_update_status();
        {
            let shared = app.shared();
            let mut s = shared.lock().unwrap();
            let m = s.metrics.as_mut().unwrap();
            m.agent_version = Some("0.5.1".into());
            m.arch = Some("x86_64".into());
            m.boot_nonce = Some("nonce-a".into());
        }
        app.settings_open = true;
        app.settings_tab = SettingsTab::Connection;
        app
    }

    /// Slice A: the target comes from the release the updater fetched, and the
    /// notice names it and pins the command to it.
    #[cfg(not(feature = "store"))]
    #[test]
    fn the_notice_names_the_release_target_and_pins_the_command() {
        let mut app = pushable_app("v0.5.2");
        assert_eq!(app.agent_target(), "v0.5.2");
        let all = joined(&render(&mut app, 1200.0, 1000.0));
        assert!(
            all.contains("behind EbbTop v0.5.2"),
            "target not named: {all}"
        );
        assert!(
            all.contains("--version v0.5.2"),
            "the copied command is not pinned to the target: {all}"
        );
        assert!(
            all.contains("journalctl --user -u ebbtop-agent.service"),
            "the notice does not keep the journal command: {all}"
        );
        // The push is offered for this host: 0.5.1, x86_64, behind the target.
        assert!(
            all.contains("Send package to host"),
            "no push control: {all}"
        );
        // A target that is only this build still compares against this build.
        let mut bare = App::with(two_source_cfg(), Some("t".into()), TokenSource::Env, None);
        assert_eq!(bare.agent_target(), version::current_version());
        bare.absorb_update_status();
        assert_eq!(bare.agent_target(), version::current_version());
    }

    /// The two directions of the target-vs-client comparison, drawn: a host at
    /// the target is quiet even though this build is older, and a host behind a
    /// newer target is flagged even though it is ahead of this build.
    #[cfg(not(feature = "store"))]
    #[test]
    fn the_notice_follows_the_release_target_not_the_client() {
        // This build is 0.5.0; the release is 0.5.1; the host runs 0.5.1.
        let mut app = pushable_app("v0.5.1");
        {
            let shared = app.shared();
            let mut s = shared.lock().unwrap();
            s.metrics.as_mut().unwrap().agent_version = Some("0.5.1".into());
        }
        let all = joined(&render(&mut app, 1200.0, 1000.0));
        assert!(
            !all.contains("behind EbbTop"),
            "a host at the target raised the notice: {all}"
        );
        // A host ahead of this client but behind the release: flagged too.
        let mut app = pushable_app("v0.6.0");
        let all = joined(&render(&mut app, 1200.0, 1000.0));
        assert!(
            all.contains("behind EbbTop v0.6.0"),
            "a host behind the target was not flagged: {all}"
        );
    }

    /// Admit a push on the selected host without the network phase, so a test
    /// can drive the state machine (the real `begin_agent_upgrade` spawns the
    /// verified-download thread).
    #[cfg(not(feature = "store"))]
    fn admit(app: &mut App, from: &str, target: &str) -> bool {
        app.agent_upgrade.begin(from, target, Some("nonce-a"))
    }

    /// Each of the five client states, drawn from the real state machine.
    #[cfg(not(feature = "store"))]
    #[test]
    fn each_pushed_upgrade_state_is_reported() {
        let now = client::now_ms();
        // in-flight
        let mut app = pushable_app("v0.5.2");
        assert!(admit(&mut app, "0.5.1", "v0.5.2"));
        let all = joined(&render(&mut app, 1200.0, 1000.0));
        assert!(
            all.contains("sending the verified package"),
            "in-flight state missing: {all}"
        );

        // upgrading (202 accepted)
        let mut app = pushable_app("v0.5.2");
        assert!(admit(&mut app, "0.5.1", "v0.5.2"));
        app.agent_upgrade
            .replied(agent_upgrade::classify(202, ""), now);
        let all = joined(&render(&mut app, 1200.0, 1000.0));
        assert!(
            all.contains("upgrading; watching the host for 180 s"),
            "upgrading state missing: {all}"
        );

        // confirmed
        let mut app = pushable_app("v0.5.2");
        assert!(admit(&mut app, "0.5.1", "v0.5.2"));
        app.agent_upgrade
            .replied(agent_upgrade::classify(202, ""), now);
        assert!(
            app.agent_upgrade
                .observe(Some("0.5.2"), Some("nonce-b"), now + 4_000)
        );
        let all = joined(&render(&mut app, 1200.0, 1000.0));
        assert!(
            all.contains("agent 0.5.1 -> 0.5.2 confirmed"),
            "confirmed state missing: {all}"
        );

        // restarted on the previous version: nonce changed, old build
        let mut app = pushable_app("v0.5.2");
        assert!(admit(&mut app, "0.5.1", "v0.5.2"));
        app.agent_upgrade
            .replied(agent_upgrade::classify(202, ""), now);
        assert!(
            app.agent_upgrade
                .observe(Some("0.5.1"), Some("nonce-b"), now + 4_000)
        );
        let all = joined(&render(&mut app, 1200.0, 1000.0));
        assert!(
            all.contains(
                "the host restarted on the previous version; the installer's account is in journalctl --user -u ebbtop-agent-upgrade"
            ),
            "restarted-on-previous state missing: {all}"
        );

        // unsupported: a named refusal that must not be retried
        let mut app = pushable_app("v0.5.2");
        assert!(admit(&mut app, "0.5.1", "v0.5.2"));
        app.agent_upgrade
            .replied(agent_upgrade::classify(403, "read-only token scope"), now);
        let all = joined(&render(&mut app, 1200.0, 1000.0));
        assert!(
            all.contains("refused a pushed upgrade: read-only token scope"),
            "unsupported state missing: {all}"
        );
        assert!(
            !app.agent_upgrade.can_push(),
            "an unsupported host must stay refused for the session"
        );

        // failed: a local failure (hash) with its reason
        let mut app = pushable_app("v0.5.2");
        assert!(admit(&mut app, "0.5.1", "v0.5.2"));
        app.agent_upgrade
            .fail("hash mismatch for ebbtop-agent-linux-x86_64.tar.gz");
        let all = joined(&render(&mut app, 1200.0, 1000.0));
        assert!(
            all.contains("pushed upgrade failed: hash mismatch"),
            "failed state missing: {all}"
        );
    }

    /// The card's no-retry rule, at the surface: after a 404 the operator's
    /// Send neither starts a worker nor reaches the agent again.
    #[cfg(not(feature = "store"))]
    #[test]
    fn a_404_leaves_one_attempt_for_the_session() {
        let mut app = pushable_app("v0.5.2");
        assert!(admit(&mut app, "0.5.1", "v0.5.2"));
        app.agent_upgrade
            .replied(agent_upgrade::classify(404, ""), client::now_ms());
        assert!(app.upgrade_rx.is_none());
        // Clicking Send now must not spawn anything: the host has no route.
        app.begin_agent_upgrade();
        assert!(
            app.upgrade_rx.is_none(),
            "a 404 started a second request in the same session"
        );
        let all = joined(&render(&mut app, 1200.0, 1000.0));
        assert!(
            all.contains("refused a pushed upgrade: agent has no upgrade endpoint"),
            "the refusal is not reported: {all}"
        );
    }

    /// Item 4 at the surface: a user-manager refusal (`501`) lands in the same
    /// sticky unsupported state as `403`/`404`, while `500` stays retryable.
    #[cfg(not(feature = "store"))]
    #[test]
    fn a_manager_501_is_sticky_and_a_500_is_retryable_at_the_surface() {
        let mut app = pushable_app("v0.5.2");
        let selection = app.agent_upgrade.selection().cloned().unwrap();
        assert!(admit(&mut app, "0.5.1", "v0.5.2"));
        let (tx, rx) = std::sync::mpsc::channel();
        app.upgrade_rx = Some((selection, rx));
        tx.send(Ok(agent_upgrade::classify(501, "unsupported manager")))
            .unwrap();
        app.poll_agent_upgrade();
        let all = joined(&render(&mut app, 1200.0, 1000.0));
        assert!(
            all.contains("refused a pushed upgrade: unsupported manager"),
            "the manager refusal is not reported: {all}"
        );
        assert!(
            !app.agent_upgrade.can_push(),
            "501 must be sticky for the session"
        );

        let mut app = pushable_app("v0.5.2");
        let selection = app.agent_upgrade.selection().cloned().unwrap();
        assert!(admit(&mut app, "0.5.1", "v0.5.2"));
        let (tx, rx) = std::sync::mpsc::channel();
        app.upgrade_rx = Some((selection, rx));
        tx.send(Ok(agent_upgrade::classify(
            500,
            "upgrade unit did not start",
        )))
        .unwrap();
        app.poll_agent_upgrade();
        assert!(
            app.agent_upgrade.can_push(),
            "500 is an operational failure and stays retryable"
        );
    }

    /// The state half of a picker switch: bump the selection generation,
    /// re-bind every mirrored observation and the push machine to the newly
    /// selected host, and reset the shared session state exactly as
    /// `start_client` does. `use_active_source` adds only the network spawn,
    /// which a headless test cannot make.
    #[cfg(not(feature = "store"))]
    fn switch_for_test(app: &mut App, idx: usize) {
        app.cfg.active = idx;
        app.selection_generation.fetch_add(1, Ordering::SeqCst);
        app.bind_observations();
        *app.shared.lock().unwrap() = State::default();
    }

    /// Overwrite the shared metrics frame a source would report.
    #[cfg(not(feature = "store"))]
    fn set_host_metrics(app: &App, version: &str, arch: Option<&str>, nonce: Option<&str>) {
        let shared = app.shared();
        let mut s = shared.lock().unwrap();
        let m = s.metrics.as_mut().expect("fake_state seeded metrics");
        m.agent_version = Some(version.into());
        m.arch = arch.map(str::to_string);
        m.boot_nonce = nonce.map(str::to_string);
    }

    /// C2, A -> B during a pending push: A's late `202` must not reconnect B,
    /// move B's state, or leave a reply attached to B.
    #[cfg(not(feature = "store"))]
    #[test]
    fn a_pending_push_on_a_never_reconnects_b_after_a_switch() {
        let mut app = pushable_app("v0.5.2");
        app.cfg.active = 0; // host-lab is A
        app.bind_observations();
        set_host_metrics(&app, "0.5.1", Some("x86_64"), Some("nonce-a"));
        let _ = render(&mut app, 1200.0, 1000.0);
        let selection = app
            .agent_upgrade
            .selection()
            .cloned()
            .expect("A is selected");
        assert!(admit(&mut app, "0.5.1", "v0.5.2"));
        let (tx, rx) = std::sync::mpsc::channel();
        app.upgrade_rx = Some((selection, rx));
        // The operator switches to B while A's push is in flight.
        switch_for_test(&mut app, 1);
        // A's accepted reply lands late.
        tx.send(Ok(agent_upgrade::Reply::Accepted)).unwrap();
        app.poll_agent_upgrade();
        assert!(
            !app.upgrade_reconnect,
            "A's reply reconnected the host selected now"
        );
        assert_eq!(
            app.agent_upgrade.phase(),
            &agent_upgrade::Phase::Idle,
            "A's reply moved B's state"
        );
        assert!(app.agent_upgrade.can_push());
        assert!(app.upgrade_rx.is_none(), "the stale reply was not retired");
    }

    /// C2, B -> A during a pending push: the same rule in the other direction.
    #[cfg(not(feature = "store"))]
    #[test]
    fn a_pending_push_on_b_never_reconnects_a_after_a_switch() {
        let mut app = pushable_app("v0.5.2"); // active is B ("lab")
        let selection = app
            .agent_upgrade
            .selection()
            .cloned()
            .expect("B is selected");
        assert!(admit(&mut app, "0.5.1", "v0.5.2"));
        let (tx, rx) = std::sync::mpsc::channel();
        app.upgrade_rx = Some((selection, rx));
        switch_for_test(&mut app, 0);
        tx.send(Ok(agent_upgrade::Reply::Accepted)).unwrap();
        app.poll_agent_upgrade();
        assert!(!app.upgrade_reconnect, "B's reply reconnected A");
        assert_eq!(app.agent_upgrade.phase(), &agent_upgrade::Phase::Idle);
        assert!(app.agent_upgrade.can_push());
    }

    /// C2: B's metrics never confirm or roll back A. After a switch the push
    /// phase is idle, so even a frame that names A's old version under a new
    /// nonce is not read as A's restart on the previous version.
    #[cfg(not(feature = "store"))]
    #[test]
    fn the_new_hosts_metrics_never_confirm_or_restart_the_old_host() {
        let mut app = pushable_app("v0.5.2");
        app.cfg.active = 0;
        app.bind_observations();
        set_host_metrics(&app, "0.5.1", Some("x86_64"), Some("nonce-a"));
        let _ = render(&mut app, 1200.0, 1000.0);
        assert!(admit(&mut app, "0.5.1", "v0.5.2"));
        app.agent_upgrade
            .replied(agent_upgrade::classify(202, ""), client::now_ms());
        switch_for_test(&mut app, 1);
        // B reports A's old version under a changed nonce: not a restart.
        app.agent_version_seen = Some("0.5.1".into());
        app.agent_boot_nonce_seen = Some("nonce-b".into());
        app.poll_agent_upgrade();
        assert_eq!(
            app.agent_upgrade.phase(),
            &agent_upgrade::Phase::Idle,
            "B's metrics restarted A on the previous version"
        );
        // B reports the target: not A's confirmation either.
        app.agent_version_seen = Some("0.5.2".into());
        app.poll_agent_upgrade();
        assert_eq!(
            app.agent_upgrade.phase(),
            &agent_upgrade::Phase::Idle,
            "B's metrics confirmed A"
        );
    }

    /// One metrics frame carrying the fields the pushed upgrade mirrors
    /// (version, arch, boot nonce), built through the real wire decode.
    #[cfg(not(feature = "store"))]
    fn metrics_event(version: &str, nonce: &str, recv_ms: u64) -> Event {
        let m: Metrics = serde_json::from_value(serde_json::json!({
            "sampled_at_ms": recv_ms,
            "cpu_total": 0.0,
            "cpu_per_core": [],
            "mem_total": 0,
            "mem_used": 0,
            "swap_total": 0,
            "swap_used": 0,
            "hostname": "host-a",
            "agent_version": version,
            "boot_nonce": nonce,
            "arch": "x86_64",
        }))
        .expect("metrics fixture");
        Event::Metrics { m, recv_ms }
    }

    /// C2 residual at the production callback boundary. A frame delivered by a
    /// task that started under an older selection generation is ignored, even
    /// when it passed the cheap pre-check and waits for the state lock across
    /// the switch. It therefore cannot confirm, restart-on-previous or price
    /// the host selected now.
    #[cfg(not(feature = "store"))]
    #[test]
    fn a_metrics_callback_from_a_stale_generation_is_ignored() {
        let mut app = pushable_app("v0.5.2");
        app.cfg.active = 0;
        app.bind_observations();
        set_host_metrics(&app, "0.5.1", Some("x86_64"), Some("nonce-a"));
        let _ = render(&mut app, 1200.0, 1000.0);
        let shared = app.shared();
        let stale = SessionSink {
            shared: shared.clone(),
            session_seq: app.session_seq.clone(),
            selection_generation: app.selection_generation.clone(),
            tag: SessionTag {
                session: app.session_seq.load(Ordering::SeqCst),
                generation: app.selection_generation.load(Ordering::SeqCst),
            },
        };
        assert!(stale.is_current(), "the frame's session is not current");

        // The interleaving the review found: the callback passes its cheap
        // check, then the switch resets the shared state and bumps the
        // generation while the callback waits for the lock.
        let mut guard = shared.lock().unwrap();
        let (started_tx, started_rx) = std::sync::mpsc::channel();
        let worker = {
            let sink = stale.clone();
            std::thread::spawn(move || {
                assert!(sink.is_current(), "the frame never passed the pre-check");
                started_tx.send(()).unwrap();
                sink.publish(metrics_event("0.5.2", "nonce-a2", 2), 2)
            })
        };
        started_rx.recv().unwrap();
        *guard = State::default();
        app.cfg.active = 1;
        app.selection_generation.fetch_add(1, Ordering::SeqCst);
        app.bind_observations();
        drop(guard);
        assert!(
            !worker.join().unwrap(),
            "a stale-generation frame was published after the switch"
        );
        assert!(
            shared.lock().unwrap().metrics.is_none(),
            "a stale-generation frame became the new host's metrics"
        );

        // The new host is mid-upgrade; the dropped frame had claimed the
        // target version, so a frame that leaked through would confirm it.
        // Its nonce matches the admission baseline, so this is a slow upgrade,
        // not a restart.
        let current = SessionSink {
            shared: shared.clone(),
            session_seq: app.session_seq.clone(),
            selection_generation: app.selection_generation.clone(),
            tag: SessionTag {
                session: app.session_seq.load(Ordering::SeqCst),
                generation: app.selection_generation.load(Ordering::SeqCst),
            },
        };
        assert!(current.publish(metrics_event("0.5.1", "nonce-a", 2), 2));
        let _ = render(&mut app, 1200.0, 1000.0);
        assert!(admit(&mut app, "0.5.1", "v0.5.2"));
        app.agent_upgrade
            .replied(agent_upgrade::classify(202, ""), client::now_ms());
        let _ = render(&mut app, 1200.0, 1000.0);
        assert_eq!(
            app.agent_version_seen.as_deref(),
            Some("0.5.1"),
            "a stale frame priced the selected host"
        );
        assert!(
            matches!(
                app.agent_upgrade.phase(),
                agent_upgrade::Phase::Upgrading { .. }
            ),
            "a stale frame confirmed or restarted the selected host: {:?}",
            app.agent_upgrade.phase()
        );

        // The current generation's callback is published normally: this is
        // the control that the guard is a generation check, not a blanket
        // refusal.
        assert!(current.publish(metrics_event("0.5.2", "nonce-b2", 3), 3));
        let _ = render(&mut app, 1200.0, 1000.0);
        assert_eq!(app.agent_version_seen.as_deref(), Some("0.5.2"));
        assert!(
            matches!(
                app.agent_upgrade.phase(),
                agent_upgrade::Phase::Confirmed { .. }
            ),
            "the current generation's frame did not confirm: {:?}",
            app.agent_upgrade.phase()
        );
    }

    /// C2: A's late `404` is kept for exactly A's selection and never
    /// suppresses B. A re-selection of the same source is a new generation, so
    /// the earlier refusal does not suppress that fresh attempt either.
    #[cfg(not(feature = "store"))]
    #[test]
    fn a_late_404_from_the_old_host_does_not_suppress_the_selected_one() {
        let mut app = pushable_app("v0.5.2");
        app.cfg.active = 0;
        app.bind_observations();
        set_host_metrics(&app, "0.5.1", Some("x86_64"), Some("nonce-a"));
        let _ = render(&mut app, 1200.0, 1000.0);
        assert!(admit(&mut app, "0.5.1", "v0.5.2"));
        let selection = app.agent_upgrade.selection().cloned().unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        app.upgrade_rx = Some((selection.clone(), rx));
        switch_for_test(&mut app, 1);
        tx.send(Ok(agent_upgrade::Reply::Unsupported {
            reason: "agent has no upgrade endpoint".into(),
        }))
        .unwrap();
        app.poll_agent_upgrade();
        assert_eq!(app.agent_upgrade.phase(), &agent_upgrade::Phase::Idle);
        assert!(
            app.agent_upgrade.can_push(),
            "A's 404 suppressed the host selected now"
        );
        assert_eq!(
            app.agent_upgrade.refusal_for(&selection),
            Some("agent has no upgrade endpoint"),
            "the refusal was not kept for the selection that sent it"
        );
        // Back to A under a new generation: the earlier refusal stays with
        // the earlier epoch, so this is a fresh, pushable attempt.
        switch_for_test(&mut app, 0);
        assert_eq!(
            app.agent_upgrade.phase(),
            &agent_upgrade::Phase::Idle,
            "the earlier generation's 404 survived the re-selection"
        );
        assert!(
            app.agent_upgrade.can_push(),
            "the earlier generation's 404 suppressed a fresh attempt"
        );
        assert_eq!(
            app.agent_upgrade
                .refusal_for(app.agent_upgrade.selection().unwrap()),
            None
        );
    }

    /// C2, picker frame: after selecting B, Settings must not show A's
    /// mirrored version/arch and Send must not dispatch to B on A's data.
    #[cfg(not(feature = "store"))]
    #[test]
    fn settings_never_shows_or_dispatches_the_previous_hosts_data() {
        let mut app = pushable_app("v0.5.2");
        app.cfg.active = 0;
        app.bind_observations();
        set_host_metrics(&app, "0.5.1", Some("x86_64"), Some("nonce-a"));
        let before = joined(&render(&mut app, 1200.0, 1000.0));
        assert!(
            before.contains("behind EbbTop v0.5.2"),
            "the old host's notice is missing: {before}"
        );
        assert!(
            before.contains("Send package to host"),
            "the old host's push control is missing: {before}"
        );
        // The frame the picker switches to B. Settings draws after the
        // switch, so this is exactly what the operator sees next.
        switch_for_test(&mut app, 1);
        let after = joined(&render(&mut app, 1200.0, 1000.0));
        assert!(
            !after.contains("behind EbbTop"),
            "A's mirrored version survived the switch: {after}"
        );
        assert!(
            !after.contains("Send package to host"),
            "Send was offered for B on A's data: {after}"
        );
        assert!(
            after.contains("source: lab"),
            "Settings does not name the newly selected host: {after}"
        );
        assert!(
            !after.contains("0.5.1"),
            "A's mirrored version is still on screen: {after}"
        );
        // And clicking Send in that frame sends nothing.
        app.begin_agent_upgrade();
        assert!(
            app.upgrade_rx.is_none(),
            "a push was dispatched to B on A's mirrored data"
        );
    }

    /// C2 control: an unchanged host still works. A reply admitted for the
    /// selected host reconnects it and the target version confirms it.
    #[cfg(not(feature = "store"))]
    #[test]
    fn an_unchanged_host_still_reconnects_and_confirms() {
        let mut app = pushable_app("v0.5.2");
        let selection = app.agent_upgrade.selection().cloned().unwrap();
        assert!(admit(&mut app, "0.5.1", "v0.5.2"));
        let (tx, rx) = std::sync::mpsc::channel();
        app.upgrade_rx = Some((selection, rx));
        tx.send(Ok(agent_upgrade::Reply::Accepted)).unwrap();
        app.poll_agent_upgrade();
        assert!(app.upgrade_reconnect, "a current 202 must reconnect");
        assert!(matches!(
            app.agent_upgrade.phase(),
            agent_upgrade::Phase::Upgrading { .. }
        ));
        assert!(app.agent_upgrade.observe(
            Some("0.5.2"),
            Some("nonce-b"),
            client::now_ms() + 4_000
        ));
        assert!(matches!(
            app.agent_upgrade.phase(),
            agent_upgrade::Phase::Confirmed { .. }
        ));
    }

    /// C2: the catch-up watch is part of the observation set, so A's "behind"
    /// state is dropped when the operator selects B; B's frames cannot log a
    /// catch-up for A.
    #[cfg(not(feature = "store"))]
    #[test]
    fn a_source_switch_drops_the_old_hosts_catch_up_watch() {
        let mut app = pushable_app("v0.5.2");
        app.cfg.active = 0;
        app.bind_observations();
        set_host_metrics(&app, "0.5.1", Some("x86_64"), Some("nonce-a"));
        let _ = render(&mut app, 1200.0, 1000.0);
        assert_eq!(
            app.agent_notice_watch.waiting_on(),
            Some("0.5.1"),
            "A was not being watched while behind"
        );
        switch_for_test(&mut app, 1);
        assert_eq!(
            app.agent_notice_watch.waiting_on(),
            None,
            "A's catch-up state followed the selection"
        );
    }

    /// Slice A item 4, proven at the surface: while a host is behind the
    /// target the notice stands and nothing is logged; the frame it reaches the
    /// target the notice is gone and exactly one line records the pair.
    #[cfg(not(feature = "store"))]
    #[test]
    fn the_notice_closes_its_loop_with_one_log_line() {
        let dir = std::env::temp_dir().join(format!("ebbtop-agent-catchup-{}", std::process::id()));
        let log = dir.join("ebbtop.log");
        store::set_test_log(Some(log.clone()));
        let mut app = pushable_app("v0.5.2");
        // Behind the target: the notice stands, and the watch is waiting.
        let all = joined(&render(&mut app, 1200.0, 1000.0));
        assert!(
            all.contains("behind EbbTop v0.5.2"),
            "notice missing: {all}"
        );
        // The host catches up on the target release.
        {
            let shared = app.shared();
            let mut s = shared.lock().unwrap();
            let m = s.metrics.as_mut().unwrap();
            m.agent_version = Some("0.5.2".into());
            m.arch = Some("x86_64".into());
            m.boot_nonce = Some("nonce-b".into());
        }
        let all = joined(&render(&mut app, 1200.0, 1000.0));
        assert!(
            !all.contains("behind EbbTop"),
            "the notice survived the catch-up: {all}"
        );
        store::set_test_log(None);
        let written = std::fs::read_to_string(&log).unwrap_or_default();
        assert_eq!(
            written.matches("agent 0.5.1 -> 0.5.2").count(),
            1,
            "the catch-up line is not logged exactly once:\n{written}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A host the push cannot serve keeps the notice and is offered no button:
    /// an agent from before the endpoint, and a host that reports no arch.
    #[cfg(not(feature = "store"))]
    #[test]
    fn a_host_without_a_pushable_package_keeps_only_the_notice() {
        for (agent, arch, needle) in [
            ("0.4.4", Some("x86_64"), "predates the upgrade endpoint"),
            ("0.5.1", None, "reports no architecture"),
            (
                "0.5.1",
                Some("aarch64"),
                "no agent package for linux/aarch64",
            ),
        ] {
            let mut app = pushable_app("v0.5.2");
            {
                let shared = app.shared();
                let mut s = shared.lock().unwrap();
                let m = s.metrics.as_mut().unwrap();
                m.agent_version = Some(agent.into());
                m.arch = arch.map(str::to_string);
            }
            let all = joined(&render(&mut app, 1200.0, 1000.0));
            assert!(
                !all.contains("Send package to host"),
                "{agent}/{arch:?}: offered a push that cannot work: {all}"
            );
            assert!(
                all.contains(needle),
                "{agent}/{arch:?}: the reason is missing: {all}"
            );
            assert!(
                all.contains("behind EbbTop v0.5.2"),
                "{agent}/{arch:?}: the notice must remain: {all}"
            );
        }
    }

    // ------------------------------------------------------------ themes ---

    /// A temp dir standing in for `%APPDATA%/ebbtop`, removed on drop.
    struct ThemeDir(std::path::PathBuf);

    impl ThemeDir {
        fn new(tag: &str) -> Self {
            let d = std::env::temp_dir().join(format!(
                "ebbtop-theme-pane-{tag}-{}-{:?}",
                std::process::id(),
                std::thread::current().id()
            ));
            let _ = std::fs::remove_dir_all(&d);
            std::fs::create_dir_all(&d).expect("temp dir");
            Self(d)
        }
        fn themes(&self) -> std::path::PathBuf {
            self.0.join("themes")
        }
        fn config(&self) -> std::path::PathBuf {
            self.0.join("config.json")
        }
    }

    impl Drop for ThemeDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// The pane applies a pick on the next frame, persists only the id, and a
    /// restart reads it back: the round trip an upgrade has to survive.
    #[test]
    fn theme_pane_pick_applies_persists_and_survives_a_restart() {
        let tmp = ThemeDir::new("pick");
        store::set_test_config(Some(tmp.config()));
        crate::theme::set_active(crate::theme::DARK, false);
        let mut app = App::with(Config::default(), Some("t".into()), TokenSource::Env, None);
        app.onboard = None;
        app.settings_open = true;
        app.settings_tab = SettingsTab::Theme;
        fake_state(&app, client::now_ms());

        let ctx = egui::Context::default();
        style(&ctx);
        let (w, h) = (960.0f32, 1000.0f32);
        frame(&ctx, &mut app, w, h, vec![]);
        let mut shapes = frame(&ctx, &mut app, w, h, vec![]);
        // The Settings window auto-sizes from wrapped content, so the row can
        // still be settling: move, re-read the row from that very frame, and
        // only then press. A click aimed at a stale rect misses the widget.
        let mut target = egui::Pos2::ZERO;
        for _ in 0..4 {
            target = text_rects(&shapes)
                .into_iter()
                .find(|(s, _)| s == "Light")
                .unwrap_or_else(|| panic!("no Light row: {:?}", texts(&shapes)))
                .1
                .center();
            shapes = frame(
                &ctx,
                &mut app,
                w,
                h,
                vec![egui::Event::PointerMoved(target)],
            );
        }
        let btn = |pressed: bool| egui::Event::PointerButton {
            pos: target,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: Default::default(),
        };
        frame(&ctx, &mut app, w, h, vec![btn(true)]);
        frame(&ctx, &mut app, w, h, vec![btn(false)]);
        let after = frame(&ctx, &mut app, w, h, vec![]);

        assert_eq!(
            app.cfg.theme, "light",
            "the pick must be recorded in config"
        );
        // The palette is live, not deferred: what the next frame draws is the
        // light scheme's page colour.
        assert_eq!(
            crate::theme::active().bg,
            crate::theme::LIGHT.bg,
            "the active palette must be the picked theme"
        );
        // The window is repainted in it, not just the stored id.
        let panel = fill_rects(&after)
            .into_iter()
            .find(|(r, c)| *c == crate::theme::LIGHT.bg && r.width() > 100.0);
        assert!(
            panel.is_some(),
            "the frame after the pick must paint the light page fill"
        );
        // Only the id is written: no colour ever enters config.json.
        let saved = std::fs::read_to_string(tmp.config()).expect("config written");
        assert!(saved.contains("\"theme\": \"light\""), "{saved}");
        assert!(!saved.contains('#'), "no colour in config.json: {saved}");

        // A restart: a fresh App reads the stored id and comes up light.
        crate::theme::set_active(crate::theme::DARK, false);
        let app = App::with(
            store::load_config(),
            Some("t".into()),
            TokenSource::Env,
            None,
        );
        assert_eq!(app.cfg.theme, "light");
        assert_eq!(
            crate::theme::active().bg,
            crate::theme::LIGHT.bg,
            "a restart must come up in the stored theme"
        );
        store::set_test_config(None);
        crate::theme::set_active(crate::theme::DARK, false);
    }

    /// A hand-written theme file is listed without a rebuild, `Reload` picks up
    /// an edit to a file already loaded, and both survive in the pane's list.
    #[test]
    fn theme_pane_lists_a_user_file_and_reload_sees_an_edit() {
        let tmp = ThemeDir::new("user");
        store::set_test_config(Some(tmp.config()));
        std::fs::create_dir_all(tmp.themes()).unwrap();
        // A theme whose page is unmistakably not the default: pure red.
        let mut red = crate::theme::DARK;
        red.bg = egui::Color32::from_rgb(0x40, 0x00, 0x00);
        std::fs::write(tmp.themes().join("my-red.json"), red.to_json()).unwrap();

        // `App::with` seeds from config; `reload_themes` is what the pane's
        // Reload button calls, and what `App::new` calls at launch.
        let mut app = App::with(Config::default(), Some("t".into()), TokenSource::Env, None);
        app.onboard = None;
        app.reload_themes(Some(tmp.themes()));
        assert_eq!(app.theme_errors.len(), 0, "{:?}", app.theme_errors);
        let listed = app.themes.iter().any(|t| t.id == "my-red");
        assert!(listed, "a user theme must be listed without a rebuild");

        app.settings_open = true;
        app.settings_tab = SettingsTab::Theme;
        let t = render(&mut app, 960.0, 1000.0);
        assert!(
            t.iter().any(|x| x.contains("my-red")),
            "the user theme name must be drawn: {t:?}"
        );

        // Edit the file, then reload: the new colour is what the pick applies.
        let mut blue = crate::theme::DARK;
        blue.bg = egui::Color32::from_rgb(0x00, 0x00, 0x40);
        std::fs::write(tmp.themes().join("my-red.json"), blue.to_json()).unwrap();
        app.reload_themes(Some(tmp.themes()));
        let i = crate::theme::resolve(&app.themes, "my-red");
        app.apply_theme(&egui::Context::default(), i);
        assert_eq!(
            crate::theme::active().bg,
            egui::Color32::from_rgb(0x00, 0x00, 0x40),
            "reload must pick up an edit to an already-loaded file"
        );
        assert_eq!(app.cfg.theme, "my-red");

        // Reload with the edited theme already active must restyle egui too:
        // the window fill and panel fill follow the new file, not the old one.
        let ctx = egui::Context::default();
        app.apply_theme(&ctx, i);
        let mut green = crate::theme::DARK;
        green.bg = egui::Color32::from_rgb(0x00, 0x40, 0x00);
        std::fs::write(tmp.themes().join("my-red.json"), green.to_json()).unwrap();
        app.reload_and_restyle(&ctx, Some(tmp.themes()));
        assert_eq!(
            ctx.global_style().visuals.panel_fill,
            egui::Color32::from_rgb(0x00, 0x40, 0x00),
            "Reload must rebuild the egui Visuals from the edited active theme"
        );
        store::set_test_config(None);
        crate::theme::set_active(crate::theme::DARK, false);
    }

    /// An OS dark/light switch while the app is running must not repaint the
    /// window in egui's default colours. egui keeps a `Style` per mode and
    /// `set_visuals` writes only the slot for `ctx.theme()`, so on the default
    /// `ThemePreference::System` the untouched slot stays at egui's defaults
    /// and a runtime flip falls back to them until restart. `apply_style` pins
    /// the preference to the palette's mode, so the slot in use is the styled
    /// one in both directions.
    #[test]
    fn an_os_theme_switch_at_runtime_keeps_the_palette() {
        // (palette, light base, the OS theme it starts on, the OS theme it
        // flips to). Starting on the matching OS theme keeps the *first* read
        // honest: it is the switch, not the initial style, that this asserts.
        for (p, light_base, from, to) in [
            (
                crate::theme::DARK,
                false,
                egui::Theme::Dark,
                egui::Theme::Light,
            ),
            (
                crate::theme::LIGHT,
                true,
                egui::Theme::Light,
                egui::Theme::Dark,
            ),
        ] {
            crate::theme::set_active(p, light_base);
            let ctx = egui::Context::default();
            apply_style(&ctx, &p, false);
            let frame = |system: egui::Theme| {
                for _ in 0..3 {
                    let mut out = ctx.run_ui(
                        egui::RawInput {
                            screen_rect: Some(egui::Rect::from_min_size(
                                egui::Pos2::ZERO,
                                egui::vec2(320.0, 200.0),
                            )),
                            system_theme: Some(system),
                            ..Default::default()
                        },
                        |_ui| {},
                    );
                    out.textures_delta.clear();
                }
                ctx.global_style().visuals.panel_fill
            };
            assert_eq!(
                frame(from),
                p.bg,
                "the palette must paint the window before any OS switch"
            );
            assert_eq!(
                frame(to),
                p.bg,
                "an OS theme switch at runtime must not reset the window to \
                 egui's default colours"
            );
        }
        crate::theme::set_active(crate::theme::DARK, false);
    }

    /// Breaking the file of the theme in use and pressing Reload keeps that
    /// theme's last good palette: the documented "the app stays on the theme it
    /// had", not a fall back to the default. The error line is still shown.
    #[test]
    fn reload_keeps_the_active_user_theme_when_its_file_breaks() {
        let tmp = ThemeDir::new("keep");
        store::set_test_config(Some(tmp.config()));
        std::fs::create_dir_all(tmp.themes()).unwrap();
        let mut mine = crate::theme::DARK;
        mine.bg = egui::Color32::from_rgb(0x00, 0x30, 0x30);
        std::fs::write(tmp.themes().join("mine.json"), mine.to_json()).unwrap();

        crate::theme::set_active(crate::theme::DARK, false);
        let mut app = App::with(Config::default(), Some("t".into()), TokenSource::Env, None);
        app.onboard = None;
        app.reload_themes(Some(tmp.themes()));
        let i = crate::theme::resolve(&app.themes, "mine");
        let ctx = egui::Context::default();
        app.apply_theme(&ctx, i);
        assert_eq!(crate::theme::active().bg, mine.bg);

        // A half-saved edit: the file no longer parses.
        std::fs::write(tmp.themes().join("mine.json"), "{\"bg\": \"#003030\"").unwrap();
        app.reload_themes(Some(tmp.themes()));
        assert_eq!(app.theme_errors.len(), 1, "{:?}", app.theme_errors);
        assert_eq!(app.theme_errors[0].file, "mine.json");
        assert_eq!(
            crate::theme::active().bg,
            mine.bg,
            "a refused edit must leave the app on the theme it had"
        );
        assert_eq!(app.cfg.theme, "mine", "the stored choice is unchanged");

        // A file that is not the active theme breaking changes nothing either.
        std::fs::write(tmp.themes().join("other.json"), "not json").unwrap();
        app.reload_themes(Some(tmp.themes()));
        assert_eq!(crate::theme::active().bg, mine.bg);

        // Fixed again: Reload picks the fixed file up.
        let mut fixed = mine;
        fixed.bg = egui::Color32::from_rgb(0x00, 0x40, 0x40);
        std::fs::write(tmp.themes().join("mine.json"), fixed.to_json()).unwrap();
        app.reload_themes(Some(tmp.themes()));
        assert_eq!(crate::theme::active().bg, fixed.bg);

        store::set_test_config(None);
        crate::theme::set_active(crate::theme::DARK, false);
    }

    /// A malformed file never reaches the palette: the app stays on the default
    /// and the pane names the file and the problem. Missing key and bad hex are
    /// both rejected whole, not defaulted colour by colour.
    #[test]
    fn theme_pane_reports_a_bad_file_and_stays_on_the_default() {
        let tmp = ThemeDir::new("bad");
        store::set_test_config(Some(tmp.config()));
        std::fs::create_dir_all(tmp.themes()).unwrap();
        std::fs::write(tmp.themes().join("truncated.json"), "{\"bg\": \"#101216\"").unwrap();
        let mut missing = crate::theme::DARK.to_json();
        // Drop one key: the file must be refused, not filled in.
        missing = missing.replace("  \"accent\": \"#5fb3e6\",\n", "");
        missing = missing.replace("  \"accent\": \"#5fb3e6\"\n", "");
        std::fs::write(tmp.themes().join("missing-key.json"), &missing).unwrap();
        std::fs::write(
            tmp.themes().join("bad-hex.json"),
            crate::theme::DARK.to_json().replace("#5fb3e6", "#5fb3zz"),
        )
        .unwrap();

        crate::theme::set_active(crate::theme::DARK, false);
        let mut app = App::with(Config::default(), Some("t".into()), TokenSource::Env, None);
        app.onboard = None;
        app.reload_themes(Some(tmp.themes()));
        assert_eq!(app.theme_errors.len(), 3, "{:?}", app.theme_errors);
        assert_eq!(
            app.themes.len(),
            crate::theme::BUILTIN.len(),
            "a broken file adds no theme"
        );
        assert_eq!(
            crate::theme::active().bg,
            crate::theme::DARK.bg,
            "a broken file must leave the app on the default palette"
        );

        app.settings_open = true;
        app.settings_tab = SettingsTab::Theme;
        let t = render(&mut app, 960.0, 1000.0);
        for name in ["truncated.json", "missing-key.json", "bad-hex.json"] {
            assert!(
                t.iter().any(|x| x.contains(name)),
                "{name} must be named in the pane: {t:?}"
            );
        }
        assert!(
            t.iter().any(|x| x.contains("accent")),
            "the missing key must be named: {t:?}"
        );
        store::set_test_config(None);
    }

    #[test]
    fn display_tab_has_display_controls() {
        let mut app = App::with(Config::default(), Some("t".into()), TokenSource::Env, None);
        app.settings_open = true;
        app.settings_tab = SettingsTab::Display;
        let t = render(&mut app, 960.0, 1000.0);
        for s in ["Top height", "log scale", "Language"] {
            assert!(t.iter().any(|x| x.contains(s)), "{s} missing: {t:?}");
        }
        // The panel grid moved to the Modules pane: a checkbox cannot express
        // duplicates, order or targets, so it must not linger here as a second
        // surface writing the same state.
        assert!(
            !t.iter().any(|x| x == "Panels"),
            "the panel grid is still on the Display tab: {t:?}"
        );
        assert!(
            !t.iter().any(|x| x.contains("Agent URL")),
            "connection fields leak: {t:?}"
        );
    }

    /// Six tab labels fit one row at the threshold the tab row uses (520 pt of
    /// window) and wrap below it. Re-derived for the sixth tab rather than
    /// inherited: the row only wraps when the labels no longer fit.
    #[test]
    fn settings_tab_row_fits_six_labels_at_the_threshold() {
        let mut app = App::with(Config::default(), Some("t".into()), TokenSource::Env, None);
        app.onboard = None;
        app.settings_open = true;
        app.settings_tab = SettingsTab::Modules;
        let mut labels = vec!["Sources", "Display", "Modules", "Theme", "Connection"];
        if cfg!(not(feature = "store")) {
            labels.push("Updates");
        }
        let rows = |f: &a11y::Frame| -> usize {
            let mut ys: Vec<i32> = f
                .nodes
                .iter()
                .filter(|n| n.name().is_some_and(|s| labels.contains(&s)))
                .filter_map(|n| n.rect.map(|r| r[1] as i32))
                .collect();
            ys.sort();
            ys.dedup();
            ys.len()
        };
        let mut walk = a11y::Walk::new();
        let f = walk.settle(&mut app, (520.0, 1000.0));
        assert_eq!(rows(&f), 1, "the tab row must stay one line at 520 px");
        // 200 % zoom in a 480x420 window is the case the wrap exists for: the
        // content cap shrinks to ~240 pt and the six labels take two rows.
        let mut walk = a11y::Walk::at_zoom(2.0);
        let f = walk.settle(&mut app, (480.0, 420.0));
        assert_eq!(rows(&f), 2, "at 200 % zoom the tab row wraps to two lines");
    }

    /// The Modules pane is the dashboard's list editor: the five kinds, their
    /// order controls, the layout choice and the reset, all on one surface.
    #[test]
    fn modules_tab_lists_the_modules_and_their_controls() {
        let mut app = App::with(Config::default(), Some("t".into()), TokenSource::Env, None);
        app.settings_open = true;
        app.settings_tab = SettingsTab::Modules;
        let t = render(&mut app, 960.0, 1000.0);
        for s in [
            "Panels",
            "Add module",
            "Reset to defaults",
            "Two columns",
            "CPU",
            "Mem",
            "Disk",
        ] {
            assert!(t.iter().any(|x| x.contains(s)), "{s} missing: {t:?}");
        }
        // CPU and memory take no target, and the pane says so instead of
        // offering a picker that would do nothing.
        assert!(
            t.iter().any(|x| x.contains("same data")),
            "the same-data note is missing: {t:?}"
        );
    }

    // ---- Dashboard modules: the list, its controls, per-instance targets ----

    /// A module header's position, from the AccessKit tree: order and columns
    /// come from the real layout, not from a flat list of painted strings.
    fn header_pos(f: &a11y::Frame, title: &str) -> (f32, f32) {
        f.nodes
            .iter()
            .find(|n| n.name().is_some_and(|s| s.starts_with(title)))
            .and_then(|n| n.rect)
            .map(|r| (r[0], r[1]))
            .unwrap_or_else(|| panic!("{title} header missing from the tree"))
    }

    /// Two disks, two GPUs (and the two interfaces `fake_state` already has),
    /// each with its own numbers, so a pinned module has something distinct to
    /// show. Applied as events, never by widening the shared base fixture.
    fn fake_second_devices(app: &App, now: u64) {
        let disk = |name: &str, total: u64, available: u64| DiskInfo {
            name: name.to_string(),
            total,
            available,
            temperature: None,
            is_partition: false,
        };
        let mut s = app.shared().lock().unwrap().clone();
        s.apply(
            Event::Disks {
                d: vec![
                    disk("/dev/nvme0n1", 1 << 40, 1 << 39),
                    disk("/dev/sda", 2 << 40, 1 << 40),
                ],
                recv_ms: now,
            },
            now,
        );
        if let Some(mut m) = s.metrics.clone() {
            m.sampled_at_ms = now;
            m.disks = vec![
                disk("/dev/nvme0n1", 1 << 40, 1 << 39),
                disk("/dev/sda", 2 << 40, 1 << 40),
            ];
            m.disk_io = vec![
                ebbtop_core::wire::DiskIo {
                    name: "nvme0n1".into(),
                    read_bytes: 4_000_000,
                    written_bytes: 1_000_000,
                },
                ebbtop_core::wire::DiskIo {
                    name: "sda".into(),
                    read_bytes: 900_000,
                    written_bytes: 100_000,
                },
            ];
            m.gpus = Some(vec![
                GpuMetrics {
                    name: "GPU Alpha".into(),
                    utilization_gpu_pct: 37,
                    mem_used_bytes: 1 << 30,
                    mem_total_bytes: 4 << 30,
                    temperature_c: Some(56.0),
                    index: 0,
                },
                GpuMetrics {
                    name: "GPU Beta".into(),
                    utilization_gpu_pct: 84,
                    mem_used_bytes: 2 << 30,
                    mem_total_bytes: 8 << 30,
                    temperature_c: Some(70.0),
                    index: 1,
                },
            ]);
            s.apply(Event::Metrics { m, recv_ms: now }, now);
        }
        *app.shared().lock().unwrap() = s;
    }

    fn modules_app() -> App {
        let mut app = App::with(Config::default(), Some("t".into()), TokenSource::Env, None);
        app.onboard = None;
        fake_state(&app, client::now_ms());
        app
    }

    /// The default screen draws today's five modules, in today's order, with
    /// CPU+GPU in the left column and memory, network and disk in the right one
    /// at 1920x1080 — and base's narrow packing at 960x1000.
    #[test]
    fn modules_default_order_and_columns() {
        let mut app = modules_app();
        let mut walk = a11y::Walk::new();
        let f = walk.settle(&mut app, (1920.0, 1080.0));
        let (cpu_x, cpu_y) = header_pos(&f, "v cpu");
        let (gpu_x, gpu_y) = header_pos(&f, "v gpu");
        let (mem_x, mem_y) = header_pos(&f, "v mem");
        let (net_x, net_y) = header_pos(&f, "v net");
        let (disk_x, disk_y) = header_pos(&f, "v disk");
        assert!(
            (cpu_x - gpu_x).abs() < 1.0,
            "cpu and gpu share the left column"
        );
        assert!(gpu_y > cpu_y, "gpu sits under cpu");
        assert!(
            (mem_x - net_x).abs() < 1.0 && (net_x - disk_x).abs() < 1.0,
            "memory, network and disk share the right column"
        );
        assert!(
            mem_y < net_y && net_y < disk_y,
            "the right column keeps its order"
        );
        assert!(
            mem_x > cpu_x + 100.0,
            "the right column starts right of the left"
        );

        // Narrow: graph panels full width, then two lanes (memory and disk
        // left, network right) — the arrangement the previous build drew.
        let mut walk = a11y::Walk::new();
        let f = walk.settle(&mut app, (960.0, 1000.0));
        let (_, cpu_y) = header_pos(&f, "v cpu");
        let (mem_x, mem_y) = header_pos(&f, "v mem");
        let (net_x, _) = header_pos(&f, "v net");
        let (disk_x, disk_y) = header_pos(&f, "v disk");
        assert!(cpu_y < mem_y, "cpu spans the frame above the lanes");
        assert!((mem_x - disk_x).abs() < 1.0, "memory and disk share a lane");
        assert!(net_x > mem_x, "network is the other lane");
        assert!(disk_y > mem_y, "disk follows memory in its lane");
    }

    /// Drive one primary-button click at `pos` through the headless walk.
    fn walk_click(w: &mut a11y::Walk, app: &mut App, pos: egui::Pos2) {
        let btn = |pressed: bool| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: Default::default(),
        };
        let screen = (1920.0, 1080.0);
        w.frame(app, screen, vec![egui::Event::PointerMoved(pos)]);
        w.frame(app, screen, vec![btn(true)]);
        w.frame(app, screen, vec![btn(false)]);
        w.frame(app, screen, vec![]);
    }

    /// A click on a module's title still collapses it, and a click on that
    /// module's actions control opens the menu without touching any state: the
    /// header's hit target stops where the control starts.
    #[test]
    fn modules_header_and_actions_clicks_do_not_cross() {
        let mut app = modules_app();
        let mut walk = a11y::Walk::new();
        let f = walk.settle(&mut app, (1920.0, 1080.0));
        let rect_of = |f: &a11y::Frame, pred: &dyn Fn(&str) -> bool| -> egui::Rect {
            let r = f
                .nodes
                .iter()
                .find(|n| n.name().is_some_and(pred))
                .and_then(|n| n.rect)
                .expect("node with bounds");
            egui::Rect::from_min_max(egui::pos2(r[0], r[1]), egui::pos2(r[2], r[3]))
        };
        let header = rect_of(&f, &|n| n.starts_with("v cpu"));
        let actions = rect_of(&f, &|n| n == "Actions");
        walk_click(
            &mut walk,
            &mut app,
            egui::pos2(header.min.x + 12.0, header.center().y),
        );
        assert!(
            app.cfg.module_list()[0].collapsed,
            "a click on the title still collapses the module"
        );
        let before = app.cfg.module_list();
        walk_click(&mut walk, &mut app, actions.center());
        assert_eq!(
            app.cfg.module_list(),
            before,
            "the actions click must not collapse, move or remove anything"
        );
        let f = walk.frame(&mut app, (1920.0, 1080.0), vec![]);
        assert!(
            f.by_name("Remove").is_some(),
            "the actions click opens the menu instead"
        );
    }

    /// Removing one instance changes nothing about the others, and adding one
    /// appends it expanded and unpinned.
    #[test]
    fn modules_add_and_remove_change_only_what_they_name() {
        let mut app = modules_app();
        let ids: Vec<u64> = app.cfg.module_list().iter().map(|m| m.id).collect();
        let (cpu, mem, net, disk) = (ids[0], ids[2], ids[3], ids[4]);
        app.cfg.update_module(mem, |m| m.collapsed = true);
        app.cfg
            .update_module(disk, |m| m.target = Some("nvme0n1".into()));
        app.cfg.remove_module(net);
        let list = app.cfg.module_list();
        assert_eq!(list.len(), 7, "five resource + three process minus one");
        assert_eq!(
            list.iter().position(|m| m.id == cpu),
            Some(0),
            "order intact"
        );
        assert!(
            list.iter()
                .find(|m| m.id == mem)
                .is_some_and(|m| m.collapsed),
            "the collapsed sibling stayed collapsed"
        );
        assert_eq!(
            list.iter()
                .find(|m| m.id == disk)
                .and_then(|m| m.target.clone())
                .as_deref(),
            Some("nvme0n1"),
            "the pinned sibling kept its target"
        );
        let added = app.cfg.add_module(store::ModuleKind::Memory);
        let list = app.cfg.module_list();
        let m = list
            .iter()
            .find(|x| x.id == added)
            .expect("the new instance");
        assert_eq!(m.kind, store::ModuleKind::Memory);
        assert!(
            !m.collapsed && m.target.is_none(),
            "new instances start plain"
        );
        assert_eq!(
            list.iter()
                .filter(|x| x.kind == store::ModuleKind::Memory)
                .count(),
            2,
            "duplicates of one kind are allowed"
        );
    }

    /// With every module removed the dashboard still draws: the Add control is
    /// the way back, no zone resurrects a module the list does not hold, and a
    /// process module re-added through the list draws again.
    #[test]
    fn modules_remove_all_keeps_the_dashboard_drawable() {
        let mut app = modules_app();
        for m in app.cfg.module_list() {
            app.cfg.remove_module(m.id);
        }
        assert!(app.cfg.module_list().is_empty());
        let t = render(&mut app, 480.0, 420.0);
        assert!(
            t.iter().any(|x| x.contains("Add module")),
            "the way back is on screen: {t:?}"
        );
        assert!(
            !t.iter().any(|x| x.contains("v proc")),
            "the process zone is part of the list too: {t:?}"
        );
        assert!(
            !t.iter().any(|x| x.contains("v cpu")),
            "no module remains: {t:?}"
        );
        app.cfg.add_module(store::ModuleKind::ProcessTable);
        let t = render(&mut app, 480.0, 420.0);
        assert!(
            t.iter().any(|x| x.contains("v proc")),
            "a process module re-added through the list draws again: {t:?}"
        );
    }

    /// Collapse is per instance.
    #[test]
    fn modules_per_instance_collapse_is_independent() {
        let mut app = modules_app();
        let first = app.cfg.module_list()[0].id;
        app.cfg.update_module(first, |m| m.collapsed = true);
        app.cfg.add_module(store::ModuleKind::Cpu);
        let t = render(&mut app, 1920.0, 1080.0);
        assert!(
            t.iter().any(|x| x.starts_with("> cpu")),
            "one instance is collapsed: {t:?}"
        );
        assert!(
            t.iter().any(|x| x.starts_with("v cpu")),
            "the other stays open: {t:?}"
        );
        assert!(
            kind_collapsed(&app.cfg, store::ModuleKind::Cpu),
            "the resolved list reads the first instance's collapse"
        );
    }

    /// A move swaps neighbours and carries collapse and target with the
    /// instance; the drawn order follows.
    #[test]
    fn modules_reorder_preserves_identity() {
        let mut app = modules_app();
        let ids: Vec<u64> = app.cfg.module_list().iter().map(|m| m.id).collect();
        app.cfg.update_module(ids[0], |m| m.collapsed = true);
        app.cfg.move_module(ids[1], -1, true);
        let list = app.cfg.module_list();
        assert_eq!(list[0].id, ids[1], "gpu moved above cpu");
        assert_eq!(list[1].id, ids[0]);
        assert!(list[1].collapsed, "collapse rides with the instance");
        let t = render(&mut app, 1920.0, 1080.0);
        let gpu = t
            .iter()
            .position(|x| x.starts_with("v gpu"))
            .expect("gpu header");
        let cpu = t
            .iter()
            .position(|x| x.starts_with("> cpu"))
            .expect("cpu header");
        assert!(gpu < cpu, "the frame follows the new order: {t:?}");
    }

    /// Reset restores exactly the pristine list; the layout choice is separate.
    #[test]
    fn modules_reset_restores_the_pristine_list() {
        let mut app = modules_app();
        let first = app.cfg.module_list()[0].id;
        app.cfg.add_module(store::ModuleKind::Disk);
        app.cfg.update_module(first, |m| m.collapsed = true);
        app.cfg.module_layout = "stacked".into();
        app.cfg.reset_modules();
        assert_eq!(app.cfg.module_list(), store::default_module_list());
        assert_eq!(
            app.cfg.module_layout, "stacked",
            "the layout is a zone setting, not part of the list"
        );
    }

    /// Two instances of one kind carry their own widget ids: two pickers, both
    /// on screen, each naming its own interface.
    #[test]
    fn modules_duplicates_have_their_own_pickers() {
        let mut app = modules_app();
        let net = app
            .cfg
            .module_list()
            .into_iter()
            .find(|m| m.kind == store::ModuleKind::Network)
            .expect("a network instance")
            .id;
        app.cfg.update_module(net, |m| m.target = Some("lo".into()));
        let second = app.cfg.add_module(store::ModuleKind::Network);
        app.cfg
            .update_module(second, |m| m.target = Some("wlp59s0".into()));
        let mut walk = a11y::Walk::new();
        let f = walk.settle(&mut app, (1920.0, 1080.0));
        let ids: std::collections::BTreeSet<String> = f
            .nodes
            .iter()
            .filter(|n| n.role == egui::Role::ComboBox)
            .map(|n| format!("{:?}", n.id))
            .collect();
        assert_eq!(ids.len(), 2, "two instances expose two distinct pickers");
        let t = render(&mut app, 1920.0, 1080.0);
        assert!(t.iter().any(|x| x == "lo"), "one picker names lo: {t:?}");
        assert!(
            t.iter().any(|x| x == "wlp59s0"),
            "the other names the wifi NIC: {t:?}"
        );
    }

    /// The list and the layout survive a restart (one save, one load).
    #[test]
    fn modules_survive_a_restart() {
        let p = std::env::temp_dir().join(format!(
            "ebbtop-modules-restart-{}.json",
            std::process::id()
        ));
        store::set_test_config(Some(p.clone()));
        let mut app = modules_app();
        let first = app.cfg.module_list()[0].id;
        app.cfg.update_module(first, |m| m.collapsed = true);
        app.cfg.add_module(store::ModuleKind::Disk);
        app.cfg.module_layout = "stacked".into();
        app.save_cfg();
        let back = store::load_config();
        store::set_test_config(None);
        assert_eq!(back.module_list(), app.cfg.module_list());
        assert_eq!(back.resolved_module_layout(), store::ModuleLayout::Stacked);
        let _ = std::fs::remove_file(&p);
    }

    /// The process zone is three module kinds in the one list, after the five
    /// resource kinds, in the order the dashboard drew them before.
    #[test]
    fn modules_process_zone_default_order_and_zones() {
        let list = store::default_module_list();
        assert_eq!(list.len(), 8);
        let kinds: Vec<store::ModuleKind> = list.iter().map(|m| m.kind).collect();
        assert_eq!(
            kinds,
            vec![
                store::ModuleKind::Cpu,
                store::ModuleKind::Gpu,
                store::ModuleKind::Memory,
                store::ModuleKind::Network,
                store::ModuleKind::Disk,
                store::ModuleKind::ProcessDetail,
                store::ModuleKind::Workloads,
                store::ModuleKind::ProcessTable,
            ]
        );
        assert!(
            list[..5]
                .iter()
                .all(|m| m.kind.zone() == store::ModuleZone::Resource)
        );
        assert!(
            list[5..]
                .iter()
                .all(|m| m.kind.zone() == store::ModuleZone::Process)
        );
        let mut app = modules_app();
        let mut walk = a11y::Walk::new();
        let f = walk.settle(&mut app, (1920.0, 1200.0));
        let (_, disk_y) = header_pos(&f, "v disk");
        let (_, wl_y) = header_pos(&f, "v workloads");
        let (_, proc_y) = header_pos(&f, "v proc");
        assert!(
            disk_y < wl_y && wl_y < proc_y,
            "default order: resources, workloads, proc table ({disk_y}, {wl_y}, {proc_y})"
        );
        assert!(
            !f.texts.iter().any(|t| t.contains("proc-detail")),
            "detail stays hidden until a row is selected: {:?}",
            f.texts
        );
    }

    /// Add, remove and reorder act on process-zone instances in the same list;
    /// a move stays inside its zone.
    #[test]
    fn modules_process_add_remove_reorder() {
        let mut app = modules_app();
        let added = app.cfg.add_module(store::ModuleKind::Workloads);
        assert_eq!(added, 9, "appended after the eight default instances");
        let list = app.cfg.module_list();
        assert_eq!(list.len(), 9);
        assert_eq!(list[8].kind, store::ModuleKind::Workloads);
        assert_eq!(list[8].column, 0, "process kinds are single-column");

        app.cfg.remove_module(7);
        let ids: Vec<u64> = app.cfg.module_list().iter().map(|m| m.id).collect();
        assert_eq!(ids, vec![1, 2, 3, 4, 5, 6, 8, 9]);

        // Move the process table (id 8) up: it swaps with ProcessDetail (6)
        // inside the process zone only, even with same_column set.
        app.cfg.move_module(8, -1, true);
        let process_order: Vec<store::ModuleKind> = app
            .cfg
            .module_list()
            .into_iter()
            .filter(|m| m.kind.zone() == store::ModuleZone::Process)
            .map(|m| m.kind)
            .collect();
        assert_eq!(
            process_order,
            vec![
                store::ModuleKind::ProcessTable,
                store::ModuleKind::ProcessDetail,
                store::ModuleKind::Workloads,
            ]
        );
        let resource_ids: Vec<u64> = app
            .cfg
            .module_list()
            .into_iter()
            .filter(|m| m.kind.zone() == store::ModuleZone::Resource)
            .map(|m| m.id)
            .collect();
        assert_eq!(
            resource_ids,
            vec![1, 2, 3, 4, 5],
            "resource order untouched"
        );

        let t = render(&mut app, 1920.0, 1700.0);
        let pos = |title: &str| {
            t.iter()
                .position(|x| x.starts_with(title))
                .unwrap_or_else(|| panic!("{title} header missing: {t:?}"))
        };
        assert!(
            pos("v proc") < pos("v workloads"),
            "the frame follows the new order: {t:?}"
        );
    }

    /// Two process tables hold their own persisted filter and sort preset; a
    /// preset never leaks into the sibling instance.
    #[test]
    fn modules_process_duplicate_tables_presets() {
        let mut app = modules_app();
        let first = module_of(&app.cfg, store::ModuleKind::ProcessTable).id;
        let second = app.cfg.add_module(store::ModuleKind::ProcessTable);
        app.cfg.update_module(first, |m| {
            m.filter = Some("zzz-no-such-row".into());
            m.sort = Some("name".into());
            m.desc = Some(false);
        });
        app.cfg.update_module(second, |m| {
            m.filter = None;
            m.sort = Some("cpu".into());
            m.desc = Some(true);
        });
        let t = render(&mut app, 1920.0, 1400.0);
        assert!(
            t.iter().any(|x| x == "0 of 401"),
            "the first table applies its own filter: {t:?}"
        );
        assert!(
            t.iter().any(|x| x == "401 of 401"),
            "the second table stays unfiltered: {t:?}"
        );
        assert!(
            t.iter().any(|x| x == "Name▲"),
            "the first table sorts by its own column: {t:?}"
        );
        assert!(
            t.iter().any(|x| x == "CPU%▼"),
            "the second table keeps its own sort: {t:?}"
        );
        assert_eq!(t.iter().filter(|x| *x == "0 of 401").count(), 1);
        // Changing the second table's filter leaves the first preset alone.
        app.cfg.update_module(second, |m| {
            m.filter = Some("hottest".into());
        });
        let t = render(&mut app, 1920.0, 1400.0);
        assert!(t.iter().any(|x| x == "0 of 401"), "{t:?}");
        assert!(
            t.iter().any(|x| x == "1 of 401"),
            "second table now filters: {t:?}"
        );
        assert_eq!(
            module_of(&app.cfg, store::ModuleKind::ProcessTable)
                .filter
                .as_deref(),
            Some("zzz-no-such-row"),
            "the first table's preset was not overwritten"
        );
    }

    /// Duplicate workload roll-ups keep their own clicked filter and sort, and
    /// the process table inherits the filters of the roll-ups above it.
    #[test]
    fn modules_process_duplicate_workloads_keep_own_presets() {
        let mut app = modules_app();
        let first = module_of(&app.cfg, store::ModuleKind::Workloads).id;
        let second = app.cfg.add_module(store::ModuleKind::Workloads);
        app.cfg.update_module(first, |m| {
            m.sort = Some("name".into());
            m.desc = Some(false);
        });
        app.cfg.update_module(second, |m| {
            m.sort = Some("pids".into());
            m.desc = Some(true);
        });
        let t = render(&mut app, 1920.0, 1500.0);
        assert!(
            t.iter().any(|x| x == "Workload▲"),
            "first roll-up sorts by name A-Z: {t:?}"
        );
        assert!(
            t.iter().any(|x| x == "PIDs▼"),
            "second roll-up sorts by pid count high-first: {t:?}"
        );
        // The two presets round-trip through the config independently.
        let back = store::parse_config(&serde_json::to_string(&app.cfg).expect("serialize"));
        let wl: Vec<store::ModuleEntry> = back
            .module_list()
            .into_iter()
            .filter(|m| m.kind == store::ModuleKind::Workloads)
            .collect();
        assert_eq!(wl.len(), 2);
        assert_eq!(wl[0].sort.as_deref(), Some("name"));
        assert_eq!(wl[0].desc, Some(false));
        assert_eq!(wl[1].sort.as_deref(), Some("pids"));
        assert_eq!(wl[1].desc, Some(true));
    }

    /// Per-instance presets and collapse survive a save/load restart.
    #[test]
    fn modules_process_presets_survive_restart() {
        let p = std::env::temp_dir().join(format!(
            "ebbtop-process-restart-{}.json",
            std::process::id()
        ));
        store::set_test_config(Some(p.clone()));
        let mut app = modules_app();
        let first = module_of(&app.cfg, store::ModuleKind::ProcessTable).id;
        let second = app.cfg.add_module(store::ModuleKind::ProcessTable);
        app.cfg.update_module(first, |m| {
            m.filter = Some("nginx".into());
            m.sort = Some("mem".into());
            m.desc = Some(false);
        });
        app.cfg.update_module(second, |m| {
            m.filter = Some("postgres".into());
            m.sort = Some("pid".into());
            m.desc = Some(true);
        });
        update_kind(&mut app.cfg, store::ModuleKind::Workloads, |m| {
            m.filter = Some("atlas-db.service".into());
            m.sort = Some("cpu".into());
            m.desc = Some(false);
        });
        set_kind_collapsed(&mut app.cfg, store::ModuleKind::ProcessDetail, true);
        app.save_cfg();
        let back = store::load_config();
        store::set_test_config(None);
        assert_eq!(back.module_list(), app.cfg.module_list());
        let tables: Vec<store::ModuleEntry> = back
            .module_list()
            .into_iter()
            .filter(|m| m.kind == store::ModuleKind::ProcessTable)
            .collect();
        assert_eq!(tables.len(), 2);
        assert_eq!(tables[0].filter.as_deref(), Some("nginx"));
        assert_eq!(tables[1].filter.as_deref(), Some("postgres"));
        assert!(kind_collapsed(&back, store::ModuleKind::ProcessDetail));
        let _ = std::fs::remove_file(&p);
    }

    /// A second process-detail instance renders the same selected process and
    /// says so in one line; a single instance shows no note. The selection is
    /// shared and no second poll exists (`detail_pid` stays one atomic).
    #[test]
    fn modules_process_detail_duplicates_share_selection_note() {
        let note = "All process-detail modules show the same selected process.";
        let mut app = modules_app();
        let second = app.cfg.add_module(store::ModuleKind::ProcessDetail);
        assert_eq!(second, 9);
        app.selected = Some(4242);
        let t = render(&mut app, 960.0, 1400.0);
        assert_eq!(
            t.iter().filter(|x| x.starts_with("v proc-detail")).count(),
            2,
            "both detail instances draw: {t:?}"
        );
        assert_eq!(
            t.iter().filter(|x| x.contains(note)).count(),
            2,
            "each detail instance carries the one-line shared-selection note: {t:?}"
        );
        assert!(
            t.iter().filter(|x| x.contains("4242 hottest-proc")).count() >= 2,
            "both instances render the same selected pid: {t:?}"
        );

        let mut single = modules_app();
        single.selected = Some(4242);
        let t = render(&mut single, 960.0, 1000.0);
        assert!(
            !t.iter().any(|x| x.contains(note)),
            "a single detail instance needs no note: {t:?}"
        );
    }

    /// The Settings pane lists both groups in one pane with the group
    /// headings, the zone explanation and every process instance.
    #[test]
    fn modules_process_pane_lists_both_groups() {
        let mut app = modules_app();
        app.settings_open = true;
        app.settings_tab = SettingsTab::Modules;
        let t = render(&mut app, 960.0, 1040.0);
        let joined = t.join("\n");
        for expected in [
            "Resource modules",
            "Process modules",
            "zone is fixed by its kind",
            "1. proc-detail",
            "2. workloads",
            "3. proc",
        ] {
            assert!(
                joined.contains(expected),
                "modules pane missing {expected:?}: {joined}"
            );
        }
    }

    /// Two disks pinned to two devices draw their own meters, each formatted
    /// from that disk's own numbers.
    #[test]
    fn target_two_disks_show_their_own_usage() {
        let mut app = modules_app();
        fake_second_devices(&app, client::now_ms());
        let disk = app
            .cfg
            .module_list()
            .into_iter()
            .find(|m| m.kind == store::ModuleKind::Disk)
            .expect("a disk instance")
            .id;
        app.cfg
            .update_module(disk, |m| m.target = Some("sda".into()));
        let second = app.cfg.add_module(store::ModuleKind::Disk);
        app.cfg
            .update_module(second, |m| m.target = Some("/dev/nvme0n1".into()));
        let t = render(&mut app, 1920.0, 1600.0);
        let sda = format!(
            "{} / {}",
            view::bytes((2u64 << 40) - (1u64 << 40)),
            view::bytes(2u64 << 40)
        );
        let nvme = format!(
            "{} / {}",
            view::bytes((1u64 << 40) - (1u64 << 39)),
            view::bytes(1u64 << 40)
        );
        assert!(t.iter().any(|x| x == &sda), "sda's own usage: {t:?}");
        assert!(t.iter().any(|x| x == &nvme), "nvme's own usage: {t:?}");
        assert!(t.iter().any(|x| x == "sda"), "the meter is labelled sda");
        assert!(t.iter().any(|x| x == "nvme0n1"), "and the other nvme0n1");
    }

    /// Two network modules pinned to two interfaces draw their own graphs.
    #[test]
    fn target_two_interfaces_draw_their_own_graphs() {
        let mut app = modules_app();
        let net = app
            .cfg
            .module_list()
            .into_iter()
            .find(|m| m.kind == store::ModuleKind::Network)
            .expect("a network instance")
            .id;
        app.cfg.update_module(net, |m| m.target = Some("lo".into()));
        let second = app.cfg.add_module(store::ModuleKind::Network);
        app.cfg
            .update_module(second, |m| m.target = Some("wlp59s0".into()));
        let t = render(&mut app, 1920.0, 1600.0);
        let rx: Vec<&String> = t.iter().filter(|x| x.starts_with("rx ")).collect();
        assert_eq!(rx.len(), 2, "each instance draws its own rx line: {t:?}");
        assert_ne!(rx[0], rx[1], "the two interfaces report different rates");
    }

    /// A pinned GPU index draws that GPU; two instances cover both devices.
    #[test]
    fn target_two_gpu_indexes_draw_their_own_device() {
        let mut app = modules_app();
        fake_second_devices(&app, client::now_ms());
        let gpu = app
            .cfg
            .module_list()
            .into_iter()
            .find(|m| m.kind == store::ModuleKind::Gpu)
            .expect("a gpu instance")
            .id;
        app.cfg.update_module(gpu, |m| m.target = Some("1".into()));
        let second = app.cfg.add_module(store::ModuleKind::Gpu);
        app.cfg
            .update_module(second, |m| m.target = Some("0".into()));
        let t = render(&mut app, 1920.0, 1600.0);
        assert!(
            t.iter().any(|x| x.contains("G1 GPU Beta")),
            "the pinned instance draws GPU 1: {t:?}"
        );
        assert!(
            t.iter().any(|x| x.contains("G0 GPU Alpha")),
            "and the other draws GPU 0: {t:?}"
        );
        assert!(t.iter().any(|x| x == "84%"), "GPU 1's own load");
        assert!(t.iter().any(|x| x == "37%"), "GPU 0's own load");
    }

    /// A target the host does not report draws the note and nothing else: no
    /// silent fallback to another device.
    #[test]
    fn target_missing_renders_the_note_not_a_fallback() {
        let mut app = modules_app();
        let disk = app
            .cfg
            .module_list()
            .into_iter()
            .find(|m| m.kind == store::ModuleKind::Disk)
            .expect("a disk instance")
            .id;
        app.cfg
            .update_module(disk, |m| m.target = Some("sdz".into()));
        let t = render(&mut app, 1920.0, 1080.0);
        assert!(
            t.iter()
                .any(|x| x.contains("sdz") && x.contains("not reported")),
            "the note names the missing target: {t:?}"
        );
        let nvme = format!(
            "{} / {}",
            view::bytes((1u64 << 40) - (1u64 << 39)),
            view::bytes(1u64 << 40)
        );
        assert!(
            !t.iter().any(|x| x == &nvme),
            "no other disk's numbers stand in: {t:?}"
        );
    }

    #[test]
    fn connection_tab_keeps_agent_url() {
        let mut app = App::with(two_source_cfg(), Some("t".into()), TokenSource::Env, None);
        app.settings_open = true;
        app.settings_tab = SettingsTab::Connection;
        let t = render(&mut app, 960.0, 1000.0);
        assert!(
            t.iter().any(|x| x.contains("Agent URL")),
            "agent url missing: {t:?}"
        );
        assert!(
            !t.iter().any(|x| x.contains("Top height")),
            "display controls leak: {t:?}"
        );
    }

    // ---- Issue 39: token beside the add row, gated Connection field --------

    /// Profile (a) of the issue: a fresh install with zero sources. The
    /// Connection tab's token field is disabled and carries a one-line reason
    /// naming what to do first, and Save cannot create a source from the URL.
    #[test]
    fn fresh_install_gates_the_connection_token_field() {
        let (_creds, dir) = isolated_state("gate-fresh");
        let mut app = App::with(Config::default(), None, TokenSource::Missing, None);
        app.onboard = None;
        app.settings_open = true;
        app.settings_tab = SettingsTab::Connection;
        assert!(
            !app.connection_token_gate(),
            "a fresh install must not open the credential gate"
        );
        let j = joined(&render(&mut app, 960.0, 1000.0));
        assert!(
            j.contains("no sources yet; add one under Sources"),
            "the empty state must still say where to add a host:\n{j}"
        );
        assert!(
            j.contains("the token field unlocks once there is a source"),
            "the gate has no one-line reason:\n{j}"
        );

        // Save with a URL typed cannot invent the first source.
        app.url_edit = "ws://10.0.0.9:45976/ws".into();
        app.token_edit = "t".into();
        app.save_settings(&egui::Context::default());
        assert!(
            app.cfg.sources.is_empty(),
            "save_settings invented a source from the URL: {:?}",
            app.cfg.sources
        );
        assert_eq!(
            app.settings_msg.as_deref(),
            Some("no sources yet; add one under Sources")
        );
        clear_isolated_state(&dir);
    }

    /// Profile (b) of the issue: an existing install with a working source and
    /// a stored credential unlocks on launch with no Test this session, so no
    /// upgrade regression.
    #[test]
    fn existing_install_unlocks_the_gate_without_a_test() {
        let (creds, dir) = isolated_state("gate-existing");
        store::save_token_for("host-lab", &seed_token()).expect("store a credential");
        let mut app = App::with(
            two_source_cfg(),
            Some(seed_token()),
            TokenSource::Keyring,
            None,
        );
        app.onboard = None;
        assert!(
            !app.source_probes.has_pass(),
            "no Test has run this session"
        );
        assert!(
            app.connection_token_gate(),
            "a stored credential must satisfy the gate on launch"
        );
        app.settings_open = true;
        app.settings_tab = SettingsTab::Connection;
        let j = joined(&render(&mut app, 960.0, 1000.0));
        assert!(
            !j.contains("the token field unlocks once there is a source"),
            "the reason must be gone when the gate is open:\n{j}"
        );
        assert!(creds.borrow().iter().any(|(u, _)| u == "host-lab"));
        clear_isolated_state(&dir);
    }

    /// Review finding 2: a host added with a blank token used to be a dead
    /// end — no credential stored, the Connection field gated shut, and a Test
    /// that cannot pass without a token. The field is open for a source that
    /// exists, so its first credential can still be entered, and Save stores it
    /// under that source's name.
    #[test]
    fn a_blank_token_source_is_given_its_first_credential_in_the_connection_tab() {
        let (creds, dir) = isolated_state("gate-nocred");
        let mut app = App::with(Config::default(), None, TokenSource::Missing, None);
        app.onboard = None;
        app.settings_open = true;
        app.settings_tab = SettingsTab::Sources;
        app.source_name_edit = "lab".into();
        app.source_url_edit = "ws://10.0.0.9:45976/ws".into();
        app.commit_new_source(&egui::Context::default());
        assert_eq!(app.cfg.sources.len(), 1, "the host was added");
        assert_eq!(
            store::load_token_for("lab").0,
            None,
            "a blank token must store nothing"
        );

        // A source that has never had a credential needs its first one: the
        // field is open, not gated, because there is nothing to overwrite.
        assert!(
            app.connection_token_gate(),
            "a source with no credential must still be able to receive one"
        );
        app.settings_tab = SettingsTab::Connection;
        let j = joined(&render(&mut app, 960.0, 1000.0));
        assert!(
            !j.contains("the token field unlocks once there is a source"),
            "the field must not show the add-a-source reason with one source:\n{j}"
        );

        app.token_edit = issued_token();
        app.save_settings(&egui::Context::default());
        assert_eq!(
            store::load_token_for("lab").0.as_deref(),
            Some(issued_token().as_str()),
            "the first credential must land under the source's name"
        );
        assert_eq!(app.token_src, TokenSource::Keyring);
        assert!(
            app.token.as_deref() == Some(issued_token().as_str()),
            "the session must use the token it just stored"
        );
        assert!(creds.borrow().iter().any(|(u, _)| u == "lab"));
        clear_isolated_state(&dir);
    }

    /// A green Test on any source opens the gate, recorded per source URL so a
    /// later failed Test on a different source cannot close it again.
    /// A completion that arrives after the pane was reset describes a host the
    /// pane no longer holds: nothing is recorded and nothing is shown.
    #[test]
    fn a_completion_after_a_reset_is_neither_recorded_nor_shown() {
        let (_creds, dir) = isolated_state("stale-completion");
        let mut app = App::with(two_source_cfg(), None, TokenSource::Missing, None);
        app.onboard = None;
        app.settings_open = true;
        app.settings_tab = SettingsTab::Sources;
        app.source_msg = Some("unchanged".into());

        app.start_probe(0);
        // Whatever starting the Test left in the banner; the point is that the
        // late result does not replace it.
        let before = app.source_msg.clone();
        assert_ne!(
            before,
            Some(crate::l10n::fmt(
                app.loc(),
                Key::ConnectedTo,
                &["stale-host"]
            )),
            "precondition: the banner must not already say the stale host"
        );
        let url0 = app.cfg.sources[0].url.clone();
        let (tx, rx) = std::sync::mpsc::channel();
        tx.send(Ok("stale-host".into())).expect("queue the result");
        app.test_rx = Some(rx);
        app.testing = true;
        app.source_probes.reset();

        app.poll_source_test();

        assert!(
            !app.is_probe_green(&url0),
            "a Test for a host the pane left must not mark it green"
        );
        assert_eq!(
            app.source_msg, before,
            "a stale success must not be announced as a connection"
        );
        assert!(
            app.source_failure.is_none(),
            "a stale failure card must not be raised either"
        );
        clear_isolated_state(&dir);
    }

    #[test]
    fn a_green_test_opens_the_gate_and_survives_a_failed_test_elsewhere() {
        let (_creds, dir) = isolated_state("gate-test");
        let mut app = App::with(two_source_cfg(), None, TokenSource::Missing, None);
        app.onboard = None;
        app.settings_open = true;
        app.settings_tab = SettingsTab::Sources;

        // Test source 0 to green, through the real poll path.
        app.start_probe(0);
        let url0 = app.cfg.sources[0].url.clone();
        let (tx, rx) = std::sync::mpsc::channel();
        tx.send(Ok("fakehost".into())).expect("queue the result");
        app.test_rx = Some(rx);
        app.testing = true;
        app.poll_source_test();
        assert!(
            app.is_probe_green(&url0),
            "a green Test must be recorded for its own source URL"
        );
        assert!(
            app.connection_token_gate(),
            "a green Test must satisfy the gate"
        );
        // The row that passed says so, and the row that failed does not.
        let j = joined(&render(&mut app, 960.0, 1000.0));
        assert!(j.contains("tested"), "no per-source green mark:\n{j}");

        // A failed Test on source 1 must not erase source 0's green record
        // (the shared source_msg/source_failure could not express this).
        app.start_probe(1);
        let (tx, rx) = std::sync::mpsc::channel();
        tx.send(Err("connect timed out".into()))
            .expect("queue the failure");
        app.test_rx = Some(rx);
        app.testing = true;
        app.poll_source_test();
        assert!(
            app.is_probe_green(&url0),
            "source 0's green Test was erased by a failure on source 1"
        );
        assert!(
            !app.is_probe_green(&app.cfg.sources[1].url),
            "source 1 must not be marked green by its failure"
        );
        assert!(
            app.connection_token_gate(),
            "the gate must stay open on source 0's Test"
        );
        clear_isolated_state(&dir);
    }

    /// A Test still in flight when the address is edited must not mark the new
    /// address green: the pass is keyed by the URL that was probed, and the
    /// edit abandons it. Settings never gates Save on a Test, so this is about
    /// the row's honest mark, not a lock.
    #[test]
    fn a_stale_completion_after_an_edited_address_marks_nothing_green() {
        let (_creds, dir) = isolated_state("settings-stale-completion");
        let mut app = App::with(two_source_cfg(), Some("t".into()), TokenSource::Env, None);
        app.onboard = None;
        app.settings_open = true;
        app.settings_tab = SettingsTab::Connection;
        let probed = app.cfg.sources[1].url.clone();
        app.start_probe(1);
        // The address is edited and saved while the Test is in flight.
        app.url_edit = "ws://192.0.2.20:45976/ws".into();
        app.save_settings(&egui::Context::default());
        let now = app.cfg.sources[1].url.clone();
        assert_ne!(now, probed, "setup: the address changed");

        let (tx, rx) = std::sync::mpsc::channel();
        tx.send(Ok("oldhost".into()))
            .expect("queue the stale result");
        app.test_rx = Some(rx);
        app.testing = true;
        app.poll_source_test();
        assert!(
            !app.is_probe_green(&probed),
            "the replaced address keeps no mark"
        );
        assert!(
            !app.is_probe_green(&now),
            "an address never tested must not be marked green by a stale result"
        );
        clear_isolated_state(&dir);
    }

    /// Settings' Save is not gated on a Test (the wizard's is): the two entry
    /// points deliberately differ there, and the shared transitions must not
    /// have quietly imported the wizard's lock.
    #[test]
    fn settings_save_is_not_gated_on_a_test() {
        let (_creds, dir) = isolated_state("settings-ungated");
        let mut app = App::with(two_source_cfg(), Some("t".into()), TokenSource::Env, None);
        app.onboard = None;
        app.settings_open = true;
        app.settings_tab = SettingsTab::Connection;
        assert!(!app.source_probes.has_pass(), "no Test has run");
        app.url_edit = "ws://192.0.2.30:45976/ws".into();
        app.save_settings(&egui::Context::default());
        assert_eq!(
            app.cfg.sources[1].url, "ws://192.0.2.30:45976/ws",
            "Settings' Save must not wait for a Test"
        );
        assert_eq!(app.settings_msg, None, "an ungated Save is not an error");
        clear_isolated_state(&dir);
    }

    /// Read-only pairing through both entry points keeps its scope: the wizard
    /// carries the `/pair` scope into the saved source, and a Settings Save that
    /// types nothing must not widen it.
    #[test]
    fn a_read_only_pairing_keeps_its_scope_through_both_entry_points() {
        let (_creds, dir) = isolated_state("read-only-pairing");
        // Wizard: pair, Test, Save.
        let mut wizard = wizard_app();
        wizard.onboard_paired(
            "host-a",
            "ws://192.0.2.10:45976/ws",
            PairOutcome {
                token: issued_token(),
                host: "host-a".into(),
                agent_version: "0.2.8".into(),
                scope: "read_only".into(),
            },
        );
        deliver_probe(&mut wizard, Ok("host-a".into()));
        let _ = render(&mut wizard, 960.0, 1000.0);
        wizard.onboard_save(&egui::Context::default());
        assert_eq!(
            wizard.cfg.sources[0].scope,
            client::Scope::ReadOnly,
            "the wizard must carry the /pair scope"
        );

        // Settings: a blank Save on that source keeps the scope as it is.
        let mut app = App::with(
            wizard.cfg.clone(),
            Some(seed_token()),
            TokenSource::Keyring,
            None,
        );
        app.onboard = None;
        app.settings_open = true;
        app.settings_tab = SettingsTab::Connection;
        app.url_edit = "ws://192.0.2.10:45976/ws".into();
        app.save_settings(&egui::Context::default());
        assert_eq!(
            app.cfg.sources[0].scope,
            client::Scope::ReadOnly,
            "a blank Save must not widen a read-only source"
        );
        clear_isolated_state(&dir);
    }

    /// A refused store on the Connection tab keeps the token for the session
    /// (the source it writes is the live one) and says where the credential is.
    #[test]
    fn a_keychain_refusal_in_settings_keeps_the_token_for_the_session() {
        let (creds, dir) = isolated_state("settings-refused");
        let cfg = two_source_cfg();
        // The Connection tab writes the ACTIVE source, so seed that one: a name
        // the fixture does not carry would make the assertion unfalsifiable.
        let target = cfg
            .active_source()
            .map(|s| s.name.clone())
            .expect("fixture has an active source");
        store::save_token_for(&target, &seed_token()).expect("seed a credential");
        let mut app = App::with(cfg, Some(seed_token()), TokenSource::Keyring, None);
        app.onboard = None;
        app.settings_open = true;
        app.settings_tab = SettingsTab::Connection;
        store::set_test_store_error(Some("locked keyring".into()));
        app.token_edit = issued_token();
        app.save_settings(&egui::Context::default());

        assert_eq!(
            app.token.as_deref(),
            Some(issued_token().as_str()),
            "the session must use the token it could not store"
        );
        assert_eq!(app.token_src, TokenSource::Error("locked keyring".into()));
        let msg = app.settings_msg.clone().unwrap_or_default();
        assert!(
            msg.contains("this session only") && msg.contains("locked keyring"),
            "the refusal must say the token is session-only and why: {msg}"
        );
        assert_eq!(
            store::load_token_for(&target).0.as_deref(),
            Some(seed_token().as_str()),
            "the refused write must leave the stored credential alone"
        );
        store::set_test_store_error(None);
        let _ = creds;
        clear_isolated_state(&dir);
    }

    /// One pane finishes the job: Name + URL + token + Add stores the source
    /// AND its credential under the source name, so the source connects with
    /// no trip to the Connection tab.
    #[test]
    fn sources_add_row_stores_the_credential_under_the_source_name() {
        let (creds, dir) = isolated_state("add-with-token");
        let mut app = App::with(Config::default(), None, TokenSource::Missing, None);
        app.onboard = None;
        app.settings_open = true;
        app.settings_tab = SettingsTab::Sources;
        app.source_name_edit = "lab".into();
        app.source_url_edit = "ws://10.0.0.9:45976/ws".into();
        app.source_token_edit = issued_token();
        app.commit_new_source(&egui::Context::default());

        assert_eq!(app.cfg.sources.len(), 1, "the host was added");
        assert_eq!(app.cfg.sources[0].name, "lab");
        assert_eq!(
            store::load_token_for("lab").0.as_deref(),
            Some(issued_token().as_str()),
            "the token must land in the OS store under the source name"
        );
        assert!(
            app.source_token_edit.is_empty(),
            "the field must not keep the secret after Add"
        );
        assert_eq!(app.cfg.active, 0, "the first source becomes active");
        assert!(creds.borrow().iter().any(|(u, _)| u == "lab"));
        clear_isolated_state(&dir);
    }

    /// A blank token is allowed: add now, paste later. The source is added
    /// with no credential, and the Connection field stays open so that "paste
    /// later" is actually reachable (review finding 2).
    #[test]
    fn sources_add_row_accepts_a_blank_token_and_keeps_the_field_open() {
        let (_creds, dir) = isolated_state("add-no-token");
        let mut app = App::with(Config::default(), None, TokenSource::Missing, None);
        app.onboard = None;
        app.settings_open = true;
        app.settings_tab = SettingsTab::Sources;
        app.source_name_edit = "lab".into();
        app.source_url_edit = "ws://10.0.0.9:45976/ws".into();
        app.commit_new_source(&egui::Context::default());
        assert_eq!(app.cfg.sources.len(), 1);
        assert_eq!(
            store::load_token_for("lab").0,
            None,
            "a blank token must store nothing"
        );
        assert!(
            app.connection_token_gate(),
            "a source that exists must be able to receive its first credential"
        );
        clear_isolated_state(&dir);
    }

    /// The add row's rejections are the same ones `validate_source()` states:
    /// empty name, duplicate name, bad URL. The typed values survive so one
    /// field can be fixed.
    #[test]
    fn sources_add_row_rejects_the_same_inputs_as_validate_source() {
        let (_creds, dir) = isolated_state("add-reject");
        let mut app = App::with(Config::default(), None, TokenSource::Missing, None);
        app.onboard = None;
        app.settings_open = true;
        app.settings_tab = SettingsTab::Sources;
        let ctx = egui::Context::default();

        // Empty name.
        app.source_name_edit = "  ".into();
        app.source_url_edit = "ws://10.0.0.9/ws".into();
        app.commit_new_source(&ctx);
        assert!(app.cfg.sources.is_empty());
        assert!(
            app.source_msg.clone().unwrap_or_default().contains("name"),
            "empty name not rejected: {:?}",
            app.source_msg
        );

        // Bad URL.
        app.source_name_edit = "lab".into();
        app.source_url_edit = "http://not-ws/ws".into();
        app.commit_new_source(&ctx);
        assert!(app.cfg.sources.is_empty());
        assert!(
            app.source_msg
                .clone()
                .unwrap_or_default()
                .contains("bad URL"),
            "bad URL not rejected: {:?}",
            app.source_msg
        );

        // Duplicate name.
        app.source_url_edit = "ws://10.0.0.9/ws".into();
        app.commit_new_source(&ctx);
        assert_eq!(app.cfg.sources.len(), 1);
        app.source_name_edit = "lab".into();
        app.source_url_edit = "ws://10.0.0.10/ws".into();
        app.commit_new_source(&ctx);
        assert_eq!(app.cfg.sources.len(), 1, "duplicate name was added");
        assert!(
            app.source_msg
                .clone()
                .unwrap_or_default()
                .contains("already"),
            "duplicate not rejected: {:?}",
            app.source_msg
        );
        clear_isolated_state(&dir);
    }

    /// A token typed into the Sources add row never reaches a rendered frame,
    /// a log line or the support summary.
    #[test]
    fn the_add_row_token_is_never_rendered_logged_or_summarised() {
        let (creds, dir) = isolated_state("add-secret");
        let log = dir.join("ebbtop.log");
        store::set_test_log(Some(log.clone()));
        let mut app = App::with(Config::default(), None, TokenSource::Missing, None);
        app.onboard = None;
        app.settings_open = true;
        app.settings_tab = SettingsTab::Sources;
        app.source_name_edit = "lab".into();
        app.source_url_edit = "ws://10.0.0.9:45976/ws".into();
        app.source_token_edit = SENTINEL.into();

        // Rendered while the secret is in the field...
        let t = render(&mut app, 960.0, 1000.0);
        assert!(
            !t.iter().any(|x| x.contains(SENTINEL)),
            "the add row rendered the token: {t:?}"
        );

        // ...and after Add, where the field is cleared.
        app.commit_new_source(&egui::Context::default());
        let t = render(&mut app, 960.0, 1000.0);
        assert!(
            !t.iter().any(|x| x.contains(SENTINEL)),
            "the add row rendered the token after Add: {t:?}"
        );
        assert!(
            !app.support_summary_text().contains(SENTINEL),
            "the support summary carried the token"
        );

        store::set_test_log(None);
        let written = std::fs::read_to_string(&log).unwrap_or_default();
        assert!(
            !written.contains(SENTINEL),
            "the log carried the token:\n{written}"
        );
        assert_eq!(
            store::load_token_for("lab").0.as_deref(),
            Some(SENTINEL),
            "the credential must be the one that was stored"
        );
        let _ = creds;
        clear_isolated_state(&dir);
    }

    /// The enabled field still overwrites the active source's token, and a
    /// store refusal keeps it for the session (`TokenSource::Error`, with the
    /// `TokenSessionOnly` note).
    #[test]
    fn an_open_gate_still_overwrites_the_active_token() {
        let (creds, dir) = isolated_state("gate-overwrite");
        store::save_token_for("lab", &seed_token()).expect("seed a credential");
        let mut app = App::with(
            two_source_cfg(),
            Some(seed_token()),
            TokenSource::Keyring,
            None,
        );
        app.onboard = None;
        assert!(app.connection_token_gate());
        app.settings_open = true;
        app.settings_tab = SettingsTab::Connection;
        app.token_edit = issued_token();
        app.save_settings(&egui::Context::default());
        assert_eq!(
            store::load_token_for("lab").0.as_deref(),
            Some(issued_token().as_str()),
            "the active source's credential must be overwritten"
        );
        assert_eq!(app.token_src, TokenSource::Keyring);
        assert!(
            app.token_edit.is_empty(),
            "the field must be cleared after a successful save"
        );
        let _ = creds;
        clear_isolated_state(&dir);
    }

    /// Issue 39 review finding 1: `save_settings()` takes `token_edit` up front,
    /// so a later read of the field always saw an empty string and the #29
    /// scope reset never fired. A typed token must put the source back to full
    /// scope; a blank one must keep the read-only scope it came with.
    #[test]
    fn connection_save_with_a_typed_token_resets_a_read_only_source() {
        let (_creds, dir) = isolated_state("save-scope-reset");
        store::save_token_for("lab", &seed_token()).expect("seed a credential");
        let mut cfg = two_source_cfg();
        cfg.sources[1].scope = client::Scope::ReadOnly;
        let mut app = App::with(cfg, Some(seed_token()), TokenSource::Keyring, None);
        app.onboard = None;
        app.settings_open = true;
        app.settings_tab = SettingsTab::Connection;

        // A typed token is the operator's manual token: full scope again.
        app.token_edit = issued_token();
        app.save_settings(&egui::Context::default());
        assert_eq!(
            app.cfg.sources[1].scope,
            client::Scope::Full,
            "a typed token must reset the source's scope to full"
        );
        assert!(
            app.token_edit.is_empty(),
            "the field must be emptied once the token is taken"
        );

        // A blank token keeps the read-only scope: nothing was typed, so there
        // is nothing that could have widened it.
        app.cfg.sources[1].scope = client::Scope::ReadOnly;
        app.token_edit.clear();
        app.save_settings(&egui::Context::default());
        assert_eq!(
            app.cfg.sources[1].scope,
            client::Scope::ReadOnly,
            "a blank Save must not widen a read-only source"
        );
        clear_isolated_state(&dir);
    }

    /// Review finding 3: a store refusal used to show `TokenSessionOnly` ("used
    /// for this session") while keeping nothing. It now keeps the token for the
    /// session exactly when the added source becomes the active one — the same
    /// contract `save_settings()` keeps — and when it cannot (a second source,
    /// where the live session belongs to another host) it says the token was
    /// NOT stored and must be re-entered.
    #[test]
    fn a_store_refusal_on_add_keeps_the_token_only_when_the_source_is_active() {
        let (_creds, dir) = isolated_state("add-store-refused");

        // (a) The first source becomes active: the session keeps the token.
        let mut app = App::with(Config::default(), None, TokenSource::Missing, None);
        app.onboard = None;
        store::set_test_store_error(Some("locked keyring".into()));
        app.source_name_edit = "lab".into();
        app.source_url_edit = "ws://10.0.0.9:45976/ws".into();
        app.source_token_edit = issued_token();
        app.commit_new_source(&egui::Context::default());
        assert_eq!(app.cfg.sources.len(), 1, "the host is still added");
        assert_eq!(
            store::load_token_for("lab").0,
            None,
            "the store refused, so nothing was stored"
        );
        assert_eq!(
            app.token.as_deref(),
            Some(issued_token().as_str()),
            "an active source's refused token must be kept for this session"
        );
        assert_eq!(app.token_src, TokenSource::Error("locked keyring".into()));
        assert!(
            !app.source_msg
                .clone()
                .unwrap_or_default()
                .contains("NOT saved"),
            "the session kept the token, so the message must not say otherwise: {:?}",
            app.source_msg
        );

        // (b) A second source does not own the live session: say it was not
        // stored instead of implying it was.
        app.source_name_edit = "lab2".into();
        app.source_url_edit = "ws://10.0.0.10:45976/ws".into();
        app.source_token_edit = seed_token();
        app.commit_new_source(&egui::Context::default());
        assert_eq!(app.cfg.sources.len(), 2);
        assert_eq!(
            app.token.as_deref(),
            Some(issued_token().as_str()),
            "a second host must not hijack the active session's token"
        );
        let msg = app.source_msg.clone().unwrap_or_default();
        assert!(
            msg.contains("NOT saved"),
            "a refusal for a non-active source must say the token was not stored: {msg}"
        );
        store::set_test_store_error(None);
        clear_isolated_state(&dir);
    }

    /// A store refusal on Add must not leak the token either: the message says
    /// it was not stored, and the secret stays out of the message, the render
    /// and the support summary.
    #[test]
    fn a_refused_add_row_token_is_never_rendered_logged_or_summarised() {
        let (_creds, dir) = isolated_state("add-refused-secret");
        let mut app = App::with(Config::default(), None, TokenSource::Missing, None);
        app.onboard = None;
        store::set_test_store_error(Some("locked keyring".into()));
        app.source_name_edit = "lab".into();
        app.source_url_edit = "ws://10.0.0.9:45976/ws".into();
        app.source_token_edit = SENTINEL.into();
        app.commit_new_source(&egui::Context::default());
        assert!(
            !app.source_msg
                .clone()
                .unwrap_or_default()
                .contains(SENTINEL),
            "the refusal message carried the token: {:?}",
            app.source_msg
        );
        let t = render(&mut app, 960.0, 1000.0);
        assert!(
            !t.iter().any(|x| x.contains(SENTINEL)),
            "the refused add row rendered the token: {t:?}"
        );
        assert!(
            !app.support_summary_text().contains(SENTINEL),
            "the support summary carried the token"
        );
        store::set_test_store_error(None);
        clear_isolated_state(&dir);
    }

    /// Review nit: the pass record is keyed by the normalized URL a Test ran
    /// against, so editing the address left a green mark on a row that was
    /// never tested. An edited URL (or a removed source) must drop the entry.
    #[test]
    fn an_edited_url_drops_the_stale_green_test_record() {
        let (_creds, dir) = isolated_state("green-stale");
        let mut app = App::with(two_source_cfg(), Some("t".into()), TokenSource::Env, None);
        app.onboard = None;
        app.settings_open = true;
        app.settings_tab = SettingsTab::Connection;

        let old = app.cfg.sources[1].url.clone();
        app.source_probes.start(old.clone());
        app.source_probes.settle(ProbeResult::Passed);
        assert!(app.is_probe_green(&old));

        // Same address: the record must survive a Save that changes nothing.
        app.url_edit = old.clone();
        app.save_settings(&egui::Context::default());
        assert!(
            app.is_probe_green(&old),
            "an unchanged address must keep its Test record"
        );

        // Edited address: the old record is gone, and the new one is not green
        // just because the old one was.
        app.url_edit = "ws://10.0.0.20:45976/ws".into();
        app.save_settings(&egui::Context::default());
        let new = app.cfg.sources[1].url.clone();
        assert_ne!(new, old, "the address must have been edited");
        assert!(
            !app.is_probe_green(&old),
            "the record for the replaced address must be dropped"
        );
        assert!(
            !app.is_probe_green(&new),
            "an edited address was never tested, so it must not be green"
        );

        // A removed source's record goes with it.
        app.source_probes.start(new.clone());
        app.source_probes.settle(ProbeResult::Passed);
        app.remove_source(1);
        assert!(
            !app.is_probe_green(&new),
            "a removed source's Test record must not outlive it"
        );
        clear_isolated_state(&dir);
    }

    /// Review nit: Enter in the add row's token field submits, so a keyboard
    /// user who pastes a token does not have to walk back up to `Add`; and it
    /// only submits once the field has lost focus to the key, never on a stray
    /// Enter pressed while some other widget has focus.
    #[test]
    fn enter_in_the_add_row_token_field_submits_the_source() {
        use crate::app::tests::a11y::Walk;
        let (_creds, dir) = isolated_state("add-enter");
        let mut app = App::with(Config::default(), None, TokenSource::Missing, None);
        app.onboard = None;
        app.settings_open = true;
        app.settings_tab = SettingsTab::Sources;
        app.source_name_edit = "lab".into();
        app.source_url_edit = "ws://10.0.0.9:45976/ws".into();
        app.source_token_edit = issued_token();

        let mut w = Walk::new();
        let screen = (960.0, 1000.0);
        w.settle(&mut app, screen);
        // Focus the token field with Tab, like a keyboard user would.
        w.focus_matching(&mut app, screen, 40, |n| {
            n.name() == Some("New source token")
        })
        .expect("the add row's token field must be a Tab stop");
        assert!(
            app.cfg.sources.is_empty(),
            "focusing the field alone must not add anything"
        );

        // Enter in the field: Add fires.
        w.frame(&mut app, screen, vec![enter_key()]);
        assert_eq!(
            app.cfg.sources.len(),
            1,
            "Enter in the token field did not submit the source"
        );
        assert_eq!(app.cfg.sources[0].name, "lab");
        assert_eq!(
            store::load_token_for("lab").0.as_deref(),
            Some(issued_token().as_str()),
            "the submitted source must have its credential stored"
        );
        assert!(
            app.source_token_edit.is_empty(),
            "the field must be cleared once the source is added"
        );
        clear_isolated_state(&dir);
    }

    /// The Settings window keeps the content inside `set_max_width(620)` at
    /// 480x420 and at 200% zoom, and the token row added by issue 39 fits in
    /// that width. The window itself is anchored centre and is allowed to be
    /// wider than a 480 pt viewport (pre-existing: the pairing hint measures
    /// 615 pt on the Sources tab, measured on the base commit too), so this
    /// pins the *content* width, which is what the layout rule names.
    #[test]
    fn settings_content_fits_set_max_width_at_minimum_size_and_200_percent() {
        use crate::app::tests::a11y::Walk;
        for zoom in [1.0f32, 2.0] {
            for (w, h) in [(480.0f32, 420.0f32), (960.0, 1000.0), (1400.0, 1000.0)] {
                for tab in [SettingsTab::Sources, SettingsTab::Connection] {
                    let mut app =
                        App::with(two_source_cfg(), Some("t".into()), TokenSource::Env, None);
                    app.onboard = None;
                    app.settings_open = true;
                    app.settings_tab = tab;
                    let mut walk = Walk::at_zoom(zoom);
                    let f = walk.settle(&mut app, (w, h));
                    let (pw, _ph) = (w / zoom, h / zoom);
                    let win = f
                        .nodes
                        .iter()
                        .find(|n| n.role == egui::Role::Window)
                        .unwrap_or_else(|| {
                            panic!("{tab:?} at {w}x{h} zoom {zoom}: no Settings window in the tree")
                        });
                    let [x0, _, x1, _] = win.rect.expect("the window has bounds");
                    let win_w = x1 - x0;
                    // 620 content + the window's own frame padding.
                    assert!(
                        win_w <= 620.0 + 16.0,
                        "{tab:?} at {w}x{h} zoom {zoom}: content exceeded set_max_width(620): \
                         window is {win_w} pt wide"
                    );
                    // Every token-row label is inside the window, not clipped
                    // out of it sideways.
                    for label in ["Token", "Agent token"] {
                        if let Some(n) = f.by_name(label)
                            && let Some([lx0, _, lx1, _]) = n.rect
                        {
                            assert!(
                                lx0 >= x0 - 1.0 && lx1 <= x1 + 1.0,
                                "{tab:?} at {w}x{h} zoom {zoom}: {label:?} sits outside the \
                                 Settings window: [{lx0}, {lx1}] vs [{x0}, {x1}]"
                            );
                        }
                    }
                    assert!(
                        win_w <= pw.max(700.0),
                        "{tab:?} at {w}x{h} zoom {zoom}: window {win_w} pt on a {pw} pt screen"
                    );
                }
            }
        }
    }

    /// The Sources add row is painted at 480x420 with three sources: the
    /// `Token` label and the field's hint are on screen, and the field is a
    /// named password input in the accessibility tree.
    #[test]
    fn the_sources_add_row_renders_token_and_add_at_minimum_size() {
        use crate::app::tests::a11y::Walk;
        let mut app = App::with(two_source_cfg(), Some("t".into()), TokenSource::Env, None);
        app.onboard = None;
        app.settings_open = true;
        app.settings_tab = SettingsTab::Sources;
        let mut walk = Walk::new();
        let f = walk.settle(&mut app, (480.0, 420.0));
        let j = f.texts.join("\n");
        assert!(
            j.contains("paste the agent token now, or add and paste it later"),
            "the add row's token hint is not painted at the minimum size:\n{j}"
        );
        assert!(j.contains("Add"), "the Add button is gone:\n{j}");
        let tok = f
            .by_name("New source token")
            .expect("the add row's token field is not in the tree at 480x420");
        assert_eq!(tok.role_name(), "PasswordInput");
    }

    /// A credential-store **error** keeps the field usable: the store holds
    /// nothing, so re-entering a token is that user's only recovery path. An
    /// env token counts as a credential the client will read. With zero sources
    /// nothing opens the gate, whatever the store says.
    #[test]
    fn a_store_error_keeps_the_field_usable_and_no_source_never_opens_it() {
        let (_creds, dir) = isolated_state("gate-src");
        let mut app = App::with(
            two_source_cfg(),
            None,
            TokenSource::Error("denied".into()),
            None,
        );
        app.onboard = None;
        assert!(
            app.connection_token_gate(),
            "a broken store must leave the field usable to re-enter a token"
        );

        let mut env = App::with(two_source_cfg(), Some("t".into()), TokenSource::Env, None);
        env.onboard = None;
        assert!(
            env.connection_token_gate(),
            "an env token is a credential the client reads"
        );

        // A source with no credential is open too (review finding 2): the field
        // is how the first one gets entered.
        let mut bare = App::with(two_source_cfg(), None, TokenSource::Missing, None);
        bare.onboard = None;
        assert!(
            bare.connection_token_gate(),
            "a source with no credential must be able to receive its first one"
        );

        // Zero sources never opens the field, even with a green Test record:
        // the Sources pane is the only way to add the first host.
        let mut none = App::with(Config::default(), None, TokenSource::Keyring, None);
        none.onboard = None;
        none.source_probes.start("ws://h/ws".into());
        none.source_probes.settle(ProbeResult::Passed);
        assert!(
            !none.connection_token_gate(),
            "zero sources must never open the field"
        );
        clear_isolated_state(&dir);
    }

    #[test]
    fn onboarding_opens_with_no_sources() {
        let app = App::with(Config::default(), None, TokenSource::Missing, None);
        assert!(app.onboard.is_some());
        let app = App::with(two_source_cfg(), Some("t".into()), TokenSource::Env, None);
        assert!(app.onboard.is_none());
    }

    #[test]
    fn onboarding_renders_welcome_fields() {
        let mut app = App::with(Config::default(), None, TokenSource::Missing, None);
        let t = render(&mut app, 960.0, 1000.0);
        for s in [
            "Welcome",
            "Name",
            "URL",
            "Token",
            "Test",
            "Save and connect",
            "Skip",
        ] {
            assert!(t.iter().any(|x| x.contains(s)), "{s} missing: {t:?}");
        }
    }

    #[test]
    fn onboarding_hides_token_value() {
        let mut app = App::with(Config::default(), None, TokenSource::Missing, None);
        app.onboard.as_mut().unwrap().token = "supersecret".into();
        let t = render(&mut app, 960.0, 1000.0);
        assert!(
            !t.iter().any(|x| x.contains("supersecret")),
            "password field leaked"
        );
    }

    #[test]
    fn onboarding_test_validates_fields() {
        let mut app = App::with(Config::default(), None, TokenSource::Missing, None);
        app.onboard_test();
        let m = app
            .onboard
            .as_ref()
            .unwrap()
            .msg
            .clone()
            .unwrap_or_default();
        assert!(m.contains("name"), "unhelpful: {m}");
    }

    #[test]
    fn onboarding_test_builds_runtime_on_demand() {
        let mut app = App::with(Config::default(), None, TokenSource::Missing, None);
        {
            let ob = app.onboard.as_mut().unwrap();
            ob.name = "h".into();
            ob.url = "ws://h/ws".into();
            ob.token = "t".into();
        }
        app.onboard_test();
        // Lazy runtime: the first Test builds it instead of reporting
        // "no runtime"; the probe is in flight (or failed fast), never
        // the missing-runtime note.
        let ob = app.onboard.as_ref().unwrap();
        assert!(ob.rx.is_some() || ob.testing, "probe never started");
        assert!(
            !ob.msg.clone().unwrap_or_default().contains("no runtime"),
            "unexpected: {:?}",
            ob.msg
        );
    }

    #[test]
    fn validate_source_rejects_empty_name() {
        let app = App::with(Config::default(), None, TokenSource::Missing, None);
        let e = app
            .validate_source("", "ws://h/ws")
            .expect_err("empty name must fail");
        assert!(e.contains("name"), "unhelpful: {e}");
    }

    #[test]
    fn source_add_rejects_bad_url() {
        let mut app = App::with(Config::default(), None, TokenSource::Missing, None);
        let e = app
            .add_source("x", "http://not-ws/ws")
            .expect_err("bad url must fail");
        assert!(e.contains("ws://"), "unhelpful: {e}");
        assert!(app.cfg.sources.is_empty());
    }

    #[test]
    fn source_add_rejects_duplicate_name() {
        let mut app = App::with(two_source_cfg(), None, TokenSource::Missing, None);
        let e = app
            .add_source("lab", "ws://10.0.0.9:1/ws")
            .expect_err("dup name must fail");
        assert!(e.contains("lab"), "unhelpful: {e}");
        assert_eq!(app.cfg.sources.len(), 2);
    }

    #[test]
    fn source_add_appends_valid() {
        let mut app = App::with(Config::default(), None, TokenSource::Missing, None);
        app.add_source("b", "ws://b/ws").expect("valid add");
        assert_eq!(app.cfg.sources.len(), 1);
        assert_eq!(app.cfg.sources[0].name, "b");
    }

    #[test]
    fn validate_source_normalizes_bare_host() {
        let app = App::with(Config::default(), None, TokenSource::Missing, None);
        let normalized = app
            .validate_source("h", "myserver")
            .expect("bare host must pass");
        assert_eq!(normalized, "ws://myserver:45976/ws");
    }

    #[test]
    fn onboard_save_requires_green_test() {
        let mut app = App::with(Config::default(), None, TokenSource::Missing, None);
        {
            let ob = app.onboard.as_mut().unwrap();
            ob.name = "h".into();
            ob.url = "ws://127.0.0.1:1/ws".into();
            ob.token = "s3cr3t".into();
        }
        let ctx = egui::Context::default();
        app.onboard_save(&ctx);
        assert!(
            app.onboard.is_some(),
            "save must not complete before a green Test"
        );
        assert!(app.cfg.sources.is_empty(), "no source without a green Test");
        let m = app
            .onboard
            .as_ref()
            .unwrap()
            .msg
            .clone()
            .unwrap_or_default();
        assert!(m.contains("Test"), "unhelpful: {m}");
    }

    fn ring_with_rate(rx: f64, tx: f64) -> Ring<NetRate> {
        let mut r = Ring::new(8);
        r.push(NetRate {
            t_ms: 1,
            rx_bps: rx,
            tx_bps: tx,
        });
        r
    }

    #[test]
    fn status_bar_shows_source_picker_with_two_sources() {
        let mut app = App::with(two_source_cfg(), Some("t".into()), TokenSource::Env, None);
        let t = render(&mut app, 960.0, 1000.0);
        assert!(
            t.iter().any(|x| x.contains("source")),
            "picker label missing: {t:?}"
        );
        assert!(
            t.iter().any(|x| x.contains("lab")),
            "active name missing: {t:?}"
        );
    }

    #[test]
    fn status_bar_names_source_without_metrics() {
        let cfg = Config {
            sources: vec![store::Source {
                name: "solo".into(),
                url: "ws://s/ws".into(),
                ..Default::default()
            }],
            ..Default::default()
        };
        let mut app = App::with(cfg, Some("t".into()), TokenSource::Env, None);
        let t = render(&mut app, 960.0, 1000.0);
        assert!(
            t.iter().any(|x| x.contains("solo")),
            "source name missing: {t:?}"
        );
        let mut app = App::with(Config::default(), Some("t".into()), TokenSource::Env, None);
        let t = render(&mut app, 960.0, 1000.0);
        assert!(
            t.iter().any(|x| x.contains("no source")),
            "empty state missing: {t:?}"
        );
        assert!(
            !t.iter().any(|x| x.contains("host-lab")),
            "legacy name leaks: {t:?}"
        );
    }

    #[test]
    fn status_bar_hides_picker_with_one_source() {
        let cfg = Config {
            sources: vec![store::Source {
                name: "solo".into(),
                url: "ws://s/ws".into(),
                ..Default::default()
            }],
            ..Default::default()
        };
        let mut app = App::with(cfg, Some("t".into()), TokenSource::Env, None);
        let t = render(&mut app, 960.0, 1000.0);
        assert!(
            !t.iter().any(|x| x.contains("source")),
            "picker should hide: {t:?}"
        );
    }

    /// Minimal live state with two disks carrying I/O, so the picker has
    /// a choice to offer.
    fn two_disk_state(app: &App) {
        let now = client::now_ms();
        let mut s = app.shared().lock().unwrap().clone();
        s.apply(Event::Connected, now);
        for k in 0..5u64 {
            let t = now - (5 - k) * 1000;
            s.apply(
                Event::Metrics {
                    m: Metrics {
                        sampled_at_ms: t,
                        cpu_total: 10.0,
                        cpu_per_core: vec![10.0],
                        mem_total: 8 << 30,
                        mem_used: 4 << 30,
                        swap_total: 0,
                        swap_used: 0,
                        hostname: "t".into(),
                        cpu_temp_c: None,
                        disks: vec![],
                        networks: vec![],
                        gpus: None,
                        load_avg: None,
                        uptime_s: None,
                        disk_io: vec![
                            DiskIo {
                                name: "nvme0n1".into(),
                                read_bytes: k * 1_000_000,
                                written_bytes: k * 100_000,
                            },
                            DiskIo {
                                name: "sda".into(),
                                read_bytes: k * 100,
                                written_bytes: k * 10,
                            },
                        ],
                        cpu_model: None,
                        agent_version: Some("0.2.8".into()),
                        boot_nonce: Some("00112233445566778899aabbccddeeff".into()),
                        arch: Some("x86_64".into()),
                    },
                    recv_ms: t + 20,
                },
                now,
            );
        }
        *app.shared().lock().unwrap() = s;
    }

    #[test]
    fn disk_box_shows_inline_picker_with_two_disks() {
        let mut app = App::with(Config::default(), Some("t".into()), TokenSource::Env, None);
        two_disk_state(&app);
        let t = render(&mut app, 960.0, 1000.0);
        assert!(
            t.iter().any(|x| x.contains("auto")),
            "disk auto missing: {t:?}"
        );
        // The picker costs no rows: graphs stay above the fold with it.
        assert!(
            t.iter().any(|x| x.contains("nvme0n1 r")),
            "busiest graph missing: {t:?}"
        );
    }

    #[test]
    fn disk_box_hides_picker_with_one_disk() {
        let mut app = App::with(Config::default(), Some("t".into()), TokenSource::Env, None);
        fake_state(&app, client::now_ms());
        // 1200px tall: at 1000px the A-12 target floors push the disk
        // rate row below the top scroll fold (see the A-5 census).
        let t = render(&mut app, 960.0, 1200.0);
        assert!(
            !t.iter().any(|x| x.contains("auto")),
            "picker should hide: {t:?}"
        );
        assert!(
            t.iter().any(|x| x.contains("nvme0n1 r")),
            "graph missing: {t:?}"
        );
    }

    #[test]
    fn disk_pick_prefers_pinned_with_data() {
        let mut io = HashMap::new();
        io.insert("nvme0n1".to_string(), ring_with_rate(100.0, 100.0));
        io.insert("sda".to_string(), ring_with_rate(1.0, 1.0));
        assert_eq!(pick_disk(&io, Some("sda")), Some("sda"));
    }

    #[test]
    fn disk_pick_falls_back_to_busiest() {
        let mut io = HashMap::new();
        io.insert("nvme0n1".to_string(), ring_with_rate(100.0, 100.0));
        io.insert("sda".to_string(), ring_with_rate(1.0, 1.0));
        assert_eq!(pick_disk(&io, Some("gone")), Some("nvme0n1"));
        assert_eq!(pick_disk(&io, None), Some("nvme0n1"));
        assert_eq!(pick_disk(&HashMap::new(), None), None);
    }

    #[test]
    fn source_remove_keeps_active_valid() {
        let mut app = App::with(two_source_cfg(), None, TokenSource::Missing, None);
        app.remove_source(1);
        assert_eq!(app.cfg.sources.len(), 1);
        assert_eq!(app.cfg.active, 0);
        let mut app = App::with(two_source_cfg(), None, TokenSource::Missing, None);
        app.remove_source(0);
        assert_eq!(app.cfg.active, 0);
        assert_eq!(app.cfg.active_source().unwrap().name, "lab");
    }

    #[test]
    fn proc_detail_shows_header_and_graph_for_selection() {
        let mut app = App::with(Config::default(), Some("t".into()), TokenSource::Env, None);
        fake_state(&app, client::now_ms());
        app.selected = Some(4242);
        let t = render(&mut app, 960.0, 1000.0);
        assert!(
            t.iter().any(|x| x.contains("proc-detail")),
            "detail title missing: {t:?}"
        );
        assert!(
            t.iter().any(|x| x.contains("4242 hottest-proc")),
            "detail pid/name missing: {t:?}"
        );
        assert!(
            t.iter().any(|x| x.contains("svc-user")),
            "detail user missing"
        );
        assert!(
            t.iter().any(|x| x.contains("Running")),
            "detail state missing"
        );
        assert!(
            t.iter().any(|x| x.contains("%") && x.contains("3.0 GiB")),
            "detail cpu/mem/rss missing: {t:?}"
        );
        assert!(
            !t.iter().any(|x| x.contains("no detail")),
            "detail should be loaded"
        );
        // Clearing the selection hides the pane entirely.
        app.selected = None;
        let t = render(&mut app, 960.0, 1000.0);
        assert!(
            !t.iter().any(|x| x.contains("proc-detail")),
            "detail should hide without selection"
        );
    }

    #[test]
    fn proc_detail_shows_no_detail_while_waiting() {
        let mut app = App::with(Config::default(), Some("t".into()), TokenSource::Env, None);
        fake_state(&app, client::now_ms());
        // No reply at all yet: same copy as the other boxes.
        app.selected = Some(7);
        app.shared().lock().unwrap().proc_detail = None;
        let t = render(&mut app, 960.0, 1000.0);
        assert!(
            t.iter().any(|x| x.contains("proc-detail")),
            "detail title missing: {t:?}"
        );
        assert!(
            t.iter().any(|x| x == "waiting for data"),
            "waiting copy missing: {t:?}"
        );
        // 4242 has detail in fake_state; pick a pid without one: stale state.
        fake_state(&app, client::now_ms());
        let t = render(&mut app, 960.0, 1000.0);
        assert!(
            t.iter().any(|x| x.contains("no detail")),
            "stale state missing: {t:?}"
        );
    }

    /// A read-only paired credential is never asked for detail, so the pane
    /// says so instead of looking like a dead selection, and the Kill action
    /// is disabled with the read-only reason (never the row-level ones).
    #[test]
    fn read_only_session_explains_the_detail_pane() {
        let mut app = App::with(Config::default(), Some("t".into()), TokenSource::Env, None);
        fake_state(&app, client::now_ms());
        {
            let shared = app.shared();
            let mut st = shared.lock().unwrap();
            // The session never requested it: exactly what a read-only
            // client's state looks like.
            st.proc_detail = None;
            st.scope_read_only = true;
        }
        app.selected = Some(4242);
        let t = render(&mut app, 960.0, 1000.0);
        assert!(
            t.iter()
                .any(|x| x == "detail unavailable for a read-only paired token"),
            "read-only reason missing: {t:?}"
        );
        assert!(
            !t.iter().any(|x| x == "waiting for data"),
            "a read-only session must not read as a pending reply: {t:?}"
        );
        assert!(
            !t.iter().any(|x| x == "no detail"),
            "a read-only session must not read as a dead pid: {t:?}"
        );
        // The control stays in place (layout does not jump) but is disabled.
        assert!(t.iter().any(|x| x == "Kill"), "kill button missing: {t:?}");
    }

    #[test]
    fn kill_gate_names_read_only_first() {
        // Read-only applies to every row, so it is the reason shown even for
        // a row that also fails a row-level rule.
        assert_eq!(kill_gate("root", 0, true), Err(Key::KillReadOnly));
        assert_eq!(kill_gate("svc-user", 1, true), Err(Key::KillReadOnly));
        assert_eq!(kill_gate("root", 1, false), Err(Key::KillRootOwned));
        assert_eq!(kill_gate("svc-user", 0, false), Err(Key::KillNoStartTimes));
        assert_eq!(kill_gate("svc-user", 1, false), Ok(()));
    }

    /// The safety net behind the disabled button: a read-only session queues
    /// nothing, whatever path opened the confirm dialog.
    #[test]
    fn queue_kill_sends_nothing_in_a_read_only_session() {
        let mut app = App::with(Config::default(), Some("t".into()), TokenSource::Env, None);
        fake_state(&app, client::now_ms());
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        app.kill_tx = Some(tx);
        app.shared().lock().unwrap().scope_read_only = true;
        app.queue_kill(
            &KillConfirm {
                pid: 4242,
                name: "hottest-proc".into(),
                start_time_ms: 1,
            },
            KillSignal::Term,
        );
        assert!(
            rx.try_recv().is_err(),
            "a read-only session must not queue a kill job"
        );
        let note = app.kill_note.clone().unwrap_or_default();
        assert!(
            note.contains("read-only paired token"),
            "unhelpful note: {note}"
        );
        assert!(app.kill_confirm.is_none(), "dialog must close");
    }

    #[test]
    fn kill_button_lives_in_detail_pane() {
        let mut app = App::with(Config::default(), Some("t".into()), TokenSource::Env, None);
        fake_state(&app, client::now_ms());
        // No selection: no detail pane, no Kill button anywhere.
        let t = render(&mut app, 960.0, 1000.0);
        assert!(!t.iter().any(|x| x.contains("proc-detail")), "{t:?}");
        assert!(
            !t.iter().any(|x| x == "Kill"),
            "kill should hide without selection: {t:?}"
        );
        // Selection with detail: header carries the Kill action.
        app.selected = Some(4242);
        let t = render(&mut app, 960.0, 1000.0);
        assert!(
            t.iter().any(|x| x == "Kill"),
            "kill button missing from detail header: {t:?}"
        );
        // Root-owned selection: button present but the dialog never opens
        // from it (disabled). Disabled state is visual; the guard is covered
        // by the enable expression on is_root_owned.
        app.selected = Some(3); // pid 3 is root in fake_state
        let t = render(&mut app, 960.0, 1000.0);
        assert!(
            t.iter().any(|x| x == "Kill"),
            "kill button should render disabled for root: {t:?}"
        );
    }

    #[test]
    fn proc_detail_collapses_like_other_panels() {
        let mut cfg = Config::default();
        set_kind_collapsed(&mut cfg, store::ModuleKind::ProcessDetail, true);
        let mut app = App::with(cfg, Some("t".into()), TokenSource::Env, None);
        fake_state(&app, client::now_ms());
        app.selected = Some(4242);
        let t = render(&mut app, 960.0, 1000.0);
        assert!(
            t.iter().any(|x| x.contains("> proc-detail")),
            "collapsed detail title missing: {t:?}"
        );
        assert!(
            !t.iter().any(|x| x.contains("4242 hottest-proc")),
            "detail header should hide when collapsed"
        );
        set_kind_collapsed(&mut app.cfg, store::ModuleKind::ProcessDetail, false);
        let t = render(&mut app, 960.0, 1000.0);
        assert!(t.iter().any(|x| x.contains("v proc-detail")));
        assert!(t.iter().any(|x| x.contains("4242 hottest-proc")));
    }

    #[test]
    fn kill_dialog_names_process_and_pid() {
        let mut app = App::with(Config::default(), Some("t".into()), TokenSource::Env, None);
        fake_state(&app, client::now_ms());
        app.kill_confirm = Some(KillConfirm {
            pid: 4242,
            name: "hottest-proc".into(),
            start_time_ms: 1_700_000_002_500,
        });
        let t = render(&mut app, 960.0, 1000.0);
        assert!(t.iter().any(|x| x.contains("Kill process")), "{t:?}");
        assert!(t.iter().any(|x| x.contains("Send SIGTERM to")), "{t:?}");
        assert!(t.iter().any(|x| x.contains("hottest-proc")), "{t:?}");
        assert!(t.iter().any(|x| x.contains("Send TERM")), "{t:?}");
        assert!(t.iter().any(|x| x.contains("Send INT")), "{t:?}");
        assert!(t.iter().any(|x| x.contains("Cancel")), "{t:?}");
        assert!(
            t.iter().any(|x| x.contains("The server will terminate")),
            "{t:?}"
        );
    }

    #[test]
    fn kill_dialog_names_active_source() {
        let mut app = App::with(two_source_cfg(), Some("t".into()), TokenSource::Env, None);
        fake_state(&app, client::now_ms());
        app.kill_confirm = Some(KillConfirm {
            pid: 4242,
            name: "hottest-proc".into(),
            start_time_ms: 1_700_000_002_500,
        });
        let t = render(&mut app, 960.0, 1000.0);
        assert!(t.iter().any(|x| x.contains("lab will terminate")), "{t:?}");
    }

    /// Re-arm a kill reply immediately before a render.
    ///
    /// The status bar retires a *successful* kill result after `KILL_OK_TTL_MS`
    /// of wall clock (`ebbtop-core` history), so a test that applies the reply
    /// once and then renders can assert on a note that expired while a loaded
    /// suite delayed the frame. Re-applying it right before the render is a
    /// harness fix only: every assertion still checks the same product
    /// behaviour. Same class as the pinned sample age in `render_age`.
    fn kill_reply(app: &App, ok: bool, error: Option<&str>) {
        let now = client::now_ms();
        app.shared().lock().unwrap().apply(
            Event::KillResult {
                r: ebbtop_core::wire::KillResult {
                    ok,
                    pid: 4242,
                    signal: "TERM".into(),
                    error: error.map(str::to_string),
                },
                recv_ms: now,
            },
            now,
        );
    }

    #[test]
    fn kill_result_shows_in_status_bar() {
        let mut app = App::with(Config::default(), Some("t".into()), TokenSource::Env, None);
        fake_state(&app, client::now_ms());
        kill_reply(&app, true, None);
        let t = render(&mut app, 960.0, 1000.0);
        assert!(t.iter().any(|x| x.contains("kill 4242 TERM sent")), "{t:?}");
        kill_reply(&app, false, Some("stale start_time"));
        let t = render(&mut app, 960.0, 1000.0);
        assert!(
            t.iter()
                .any(|x| x.contains("kill 4242 refused: stale start_time")),
            "{t:?}"
        );
    }

    #[test]
    fn kill_success_expires_and_selection_clears_refusal() {
        let mut app = App::with(Config::default(), Some("t".into()), TokenSource::Env, None);
        let now = client::now_ms();
        fake_state(&app, now);
        // A success received a minute ago is expired: hidden.
        app.shared().lock().unwrap().apply(
            Event::KillResult {
                r: ebbtop_core::wire::KillResult {
                    ok: true,
                    pid: 4242,
                    signal: "TERM".into(),
                    error: None,
                },
                recv_ms: now - 60_000,
            },
            now,
        );
        let t = render(&mut app, 960.0, 1000.0);
        assert!(
            !t.iter().any(|x| x.contains("kill 4242")),
            "expired success should hide: {t:?}"
        );
        // A fresh refusal shows...
        app.shared().lock().unwrap().apply(
            Event::KillResult {
                r: ebbtop_core::wire::KillResult {
                    ok: false,
                    pid: 4242,
                    signal: "TERM".into(),
                    error: Some("stale start_time".into()),
                },
                recv_ms: now,
            },
            now,
        );
        let t = render(&mut app, 960.0, 1000.0);
        assert!(t.iter().any(|x| x.contains("kill 4242 refused")), "{t:?}");
        // ...until the selection changes, which retires it via the mirror.
        app.selected = Some(7);
        let t = render(&mut app, 960.0, 1000.0);
        assert!(
            !t.iter().any(|x| x.contains("kill 4242")),
            "selection change should clear: {t:?}"
        );
    }

    fn rich_detail(app: &App) {
        let shared = app.shared();
        let mut s = shared.lock().unwrap();
        let p = &mut s.proc_detail.as_mut().unwrap().process;
        p.command = "/usr/bin/hottest-proc --serve --port 8080".into();
        p.shared_mem_bytes = Some(512 << 20);
        p.cpu_time_user = 1_500_000;
        p.cpu_time_system = 500_000;
        p.working_directory = Some("/home/user/work".into());
        p.executable_path = Some("/usr/bin/hottest-proc".into());
        p.child_processes = vec![kid(5001, "worker-a"), kid(5002, "worker-b")];
        p.threads = (0..7u32)
            .map(|k| ebbtop_core::wire::ThreadInfo {
                tid: 9001 + k,
                name: format!("t{k}"),
                cpu_time_user: (7 - k) as u64 * 1_000_000,
                cpu_time_system: 0,
                status: "Running".into(),
            })
            .collect();
    }

    fn kid(pid: u32, name: &str) -> ebbtop_core::wire::DetailedProcessInfo {
        ebbtop_core::wire::DetailedProcessInfo {
            pid,
            name: name.into(),
            ..Default::default()
        }
    }

    #[test]
    fn local_datetime_shapes() {
        assert_eq!(local_datetime(0), "--");
        let s = local_datetime(1_762_500_000);
        assert_eq!(s.len(), 16, "shape: {s}");
        assert!(s.starts_with("20"), "shape: {s}");
    }

    #[test]
    fn proc_detail_shows_extended_facts() {
        let mut app = App::with(Config::default(), Some("t".into()), TokenSource::Env, None);
        fake_state(&app, client::now_ms());
        rich_detail(&app);
        app.selected = Some(4242);
        let t = render(&mut app, 960.0, 1000.0);
        for s in [
            "vmem 4.0 GiB",
            "shared 512 MiB",
            "cpu 2.0s",
            "cwd /home/user/work",
            "Copy",
        ] {
            assert!(t.iter().any(|x| x.contains(s)), "{s} missing: {t:?}");
        }
        assert!(
            t.iter().any(|x| x.contains("started 20")),
            "started missing: {t:?}"
        );
    }

    #[test]
    fn proc_detail_lists_children() {
        let mut app = App::with(Config::default(), Some("t".into()), TokenSource::Env, None);
        fake_state(&app, client::now_ms());
        rich_detail(&app);
        app.selected = Some(4242);
        let t = render(&mut app, 960.0, 1000.0);
        for s in ["children:", "5001 worker-a", "5002 worker-b"] {
            assert!(t.iter().any(|x| x.contains(s)), "{s} missing: {t:?}");
        }
    }

    #[test]
    fn proc_detail_shows_top_threads() {
        let mut app = App::with(Config::default(), Some("t".into()), TokenSource::Env, None);
        fake_state(&app, client::now_ms());
        rich_detail(&app);
        app.selected = Some(4242);
        let t = render(&mut app, 960.0, 1000.0);
        assert!(
            t.iter().any(|x| x.contains("TID")),
            "thread header missing: {t:?}"
        );
        assert!(
            t.iter().any(|x| x.contains("9001")),
            "top thread missing: {t:?}"
        );
        assert!(
            t.iter().any(|x| x.contains("9001 t0 R 7.0s")),
            "top thread row wrong: {t:?}"
        );
        assert!(
            t.iter().any(|x| x.contains("+2 more")),
            "overflow missing: {t:?}"
        );
    }

    #[test]
    fn proc_detail_hides_empty_threads_and_children() {
        let mut app = App::with(Config::default(), Some("t".into()), TokenSource::Env, None);
        fake_state(&app, client::now_ms());
        app.selected = Some(4242);
        let t = render(&mut app, 960.0, 1000.0);
        assert!(
            !t.iter().any(|x| x.contains("TID")),
            "threads should hide: {t:?}"
        );
        assert!(
            !t.iter().any(|x| x.contains("children:")),
            "children should hide: {t:?}"
        );
    }

    #[test]
    fn proc_detail_surfaces_command_facts_and_exe() {
        let mut app = App::with(Config::default(), Some("t".into()), TokenSource::Env, None);
        fake_state(&app, client::now_ms());
        {
            let shared = app.shared();
            let mut s = shared.lock().unwrap();
            let p = &mut s.proc_detail.as_mut().unwrap().process;
            p.command = "/usr/bin/hottest-proc --serve --port 8080".into();
            p.fd_count = Some(42);
            p.read_bytes = Some(1 << 30);
            p.write_bytes = Some(1 << 20);
            p.executable_path = Some("/usr/bin/hottest-proc".into());
        }
        app.selected = Some(4242);
        let t = render(&mut app, 960.0, 1000.0);
        assert!(
            t.iter().any(|x| x.contains("--serve --port 8080")),
            "command missing: {t:?}"
        );
        assert!(
            t.iter().any(|x| x.contains("threads 3 · fds 42 · ppid 1")),
            "facts missing: {t:?}"
        );
        assert!(
            t.iter().any(|x| x.contains("r 1.0 GiB · w 1.0 MiB")),
            "io missing: {t:?}"
        );
        assert!(
            t.iter().any(|x| x.contains("/usr/bin/hottest-proc")),
            "exe missing: {t:?}"
        );
    }

    #[test]
    fn disk_box_caps_meters_and_drops_text_lines() {
        let mut app = App::with(Config::default(), Some("t".into()), TokenSource::Env, None);
        let now = client::now_ms();
        fake_state(&app, now);
        // Six disks, increasing fullness: only the four fullest get meters.
        let disks: Vec<DiskInfo> = (0..6)
            .map(|i| DiskInfo {
                name: format!("/dev/sd{}", (b'a' + i) as char),
                total: 1 << 40,
                available: (1 << 40) - (i as u64 + 1) * (1 << 37),
                temperature: None,
                is_partition: false,
            })
            .collect();
        app.shared().lock().unwrap().apply(
            Event::Disks {
                d: disks,
                recv_ms: now,
            },
            now,
        );
        let t = render(&mut app, 1920.0, 1080.0);
        assert!(t.iter().any(|x| x == "sdf"), "fullest disk missing: {t:?}");
        assert!(
            !t.iter().any(|x| x == "sda"),
            "emptiest disk should be capped: {t:?}"
        );
        assert!(
            !t.iter().any(|x| x == "sdb"),
            "fifth disk should be capped: {t:?}"
        );
        assert!(
            t.iter().any(|x| x.contains("+2 more")),
            "overflow count missing: {t:?}"
        );
        assert!(
            !t.iter().any(|x| x.contains("/s  w")),
            "per-disk text lines should be gone: {t:?}"
        );
    }

    #[test]
    fn status_bar_keeps_state_and_moves_diagnostics_to_tooltip() {
        let mut app = App::with(Config::default(), Some("t".into()), TokenSource::Env, None);
        fake_state(&app, client::now_ms());
        app.shared().lock().unwrap().reconnects = 3;
        let t = render(&mut app, 1920.0, 1080.0);
        assert!(t.iter().any(|x| x.contains(" LIVE ")), "{t:?}");
        assert!(t.iter().any(|x| x.contains("host-lab")), "{t:?}");
        assert!(
            !t.iter().any(|x| x.contains("sample ")),
            "sample belongs in the tooltip: {t:?}"
        );
        assert!(
            !t.iter().any(|x| x.contains("tick p95")),
            "tick p95 belongs in the tooltip: {t:?}"
        );
        assert!(
            !t.iter().any(|x| x.contains("reconnects")),
            "reconnects belong in the tooltip: {t:?}"
        );
    }

    #[test]
    fn escape_clears_selection() {
        let mut app = App::with(Config::default(), Some("t".into()), TokenSource::Env, None);
        fake_state(&app, client::now_ms());
        app.selected = Some(4242);
        let t = render(&mut app, 960.0, 1000.0);
        assert!(
            t.iter().any(|x| x.contains("proc-detail")),
            "setup: detail should show"
        );
        let t = render_with(&mut app, 960.0, 1000.0, vec![esc_key()]);
        assert!(
            !t.iter().any(|x| x.contains("proc-detail")),
            "esc should clear selection: {t:?}"
        );
    }

    #[test]
    fn narrow_bar_keeps_refusal_but_hides_success() {
        let mut app = App::with(Config::default(), Some("t".into()), TokenSource::Env, None);
        fake_state(&app, client::now_ms());
        // Re-arm the reply before every render (see `kill_reply`): a frame that
        // lands late under a loaded suite would otherwise assert on a success
        // reply the bar has already retired. Assertions are unchanged.
        // Refusal stays visible at 640 px.
        kill_reply(&app, false, Some("pid 1"));
        let t = render(&mut app, 640.0, 520.0);
        assert!(
            t.iter().any(|x| x.contains("kill 4242 refused")),
            "refusal must show narrow: {t:?}"
        );
        // Transient success hides at 640 px but shows wide.
        kill_reply(&app, true, None);
        let t = render(&mut app, 640.0, 520.0);
        assert!(
            !t.iter().any(|x| x.contains("kill 4242")),
            "success should hide narrow: {t:?}"
        );
        kill_reply(&app, true, None);
        let t = render(&mut app, 960.0, 1000.0);
        assert!(t.iter().any(|x| x.contains("kill 4242 TERM sent")), "{t:?}");
    }

    /// Real GPU render to PNG for visual review. Run explicitly:
    /// EBBTOP_SHOT_DIR=/tmp/x cargo test -p ebbtop-gui screenshot -- --ignored
    #[test]
    #[ignore]
    fn screenshot() {
        // P3b scenes reuse this: one 960x1040 frame of whatever the app draws.
        fn shot(dir: &std::path::Path, name: &str, mut app: App) {
            let mut harness = egui_kittest::Harness::builder()
                .with_size(egui::vec2(960.0, 1040.0))
                .wgpu()
                .build_ui(move |ui| {
                    style(ui.ctx());
                    // Debug-only id-clash warnings draw a glyph this machine's
                    // fonts lack, which aborts the snapshot instead of saving it.
                    ui.ctx().options_mut(|o| o.warn_on_id_clash = false);
                    app.draw(ui)
                });
            for _ in 0..4 {
                harness.step();
            }
            let img = harness.render().expect("render");
            let path = dir.join(name);
            img.save(&path).expect("save");
            eprintln!("wrote {}", path.display());
        }
        let dir =
            std::path::PathBuf::from(std::env::var("EBBTOP_SHOT_DIR").expect("EBBTOP_SHOT_DIR"));
        for (w, h) in [(960.0f32, 1040.0f32), (1920.0, 1080.0), (640.0, 520.0)] {
            let mut app = App::with(Config::default(), Some("t".into()), TokenSource::Env, None);
            app.onboard = None;
            fake_state(&app, client::now_ms());
            let mut harness = egui_kittest::Harness::builder()
                .with_size(egui::vec2(w, h))
                .wgpu()
                .build_ui(|ui| {
                    style(ui.ctx());
                    // Debug-only id-clash warnings draw a glyph this machine's
                    // fonts lack, which aborts the snapshot instead of saving it.
                    ui.ctx().options_mut(|o| o.warn_on_id_clash = false);
                    app.draw(ui)
                });
            for _ in 0..4 {
                harness.step();
            }
            let img = harness.render().expect("render");
            let path = dir.join(format!("ebbtop-{w}x{h}.png"));
            img.save(&path).expect("save");
            eprintln!("wrote {}", path.display());
        }
        // Extra shot with the hottest process selected so the extended
        // inspector (facts, children, threads, CPU+RSS graphs) is visible.
        {
            let (w, h) = (960.0f32, 1040.0f32);
            let mut app = App::with(Config::default(), Some("t".into()), TokenSource::Env, None);
            app.onboard = None;
            fake_state(&app, client::now_ms());
            rich_detail(&app);
            app.selected = Some(4242);
            let mut harness = egui_kittest::Harness::builder()
                .with_size(egui::vec2(w, h))
                .wgpu()
                .build_ui(|ui| {
                    style(ui.ctx());
                    // Debug-only id-clash warnings draw a glyph this machine's
                    // fonts lack, which aborts the snapshot instead of saving it.
                    ui.ctx().options_mut(|o| o.warn_on_id_clash = false);
                    app.draw(ui)
                });
            for _ in 0..4 {
                harness.step();
            }
            let img = harness.render().expect("render");
            let path = dir.join(format!("ebbtop-{w}x{h}-detail.png"));
            img.save(&path).expect("save");
            eprintln!("wrote {}", path.display());
        }
        // First-run wizard, floating over an empty main view.
        {
            let (w, h) = (960.0f32, 1040.0f32);
            let mut app = App::with(Config::default(), None, TokenSource::Missing, None);
            let mut harness = egui_kittest::Harness::builder()
                .with_size(egui::vec2(w, h))
                .wgpu()
                .build_ui(|ui| {
                    style(ui.ctx());
                    // Debug-only id-clash warnings draw a glyph this machine's
                    // fonts lack, which aborts the snapshot instead of saving it.
                    ui.ctx().options_mut(|o| o.warn_on_id_clash = false);
                    app.draw(ui)
                });
            for _ in 0..4 {
                harness.step();
            }
            let img = harness.render().expect("render");
            let path = dir.join(format!("ebbtop-{w}x{h}-onboard.png"));
            img.save(&path).expect("save");
            eprintln!("wrote {}", path.display());
        }
        // Settings on the Sources tab with two hosts configured.
        {
            let (w, h) = (960.0f32, 1040.0f32);
            let mut app = App::with(two_source_cfg(), Some("t".into()), TokenSource::Env, None);
            fake_state(&app, client::now_ms());
            app.settings_open = true;
            app.settings_tab = SettingsTab::Sources;
            let mut harness = egui_kittest::Harness::builder()
                .with_size(egui::vec2(w, h))
                .wgpu()
                .build_ui(|ui| {
                    style(ui.ctx());
                    // Debug-only id-clash warnings draw a glyph this machine's
                    // fonts lack, which aborts the snapshot instead of saving it.
                    ui.ctx().options_mut(|o| o.warn_on_id_clash = false);
                    app.draw(ui)
                });
            for _ in 0..4 {
                harness.step();
            }
            let img = harness.render().expect("render");
            let path = dir.join(format!("ebbtop-{w}x{h}-settings.png"));
            img.save(&path).expect("save");
            eprintln!("wrote {}", path.display());
        }
        // CPU and GPU panels collapsed: the header line is the only place the
        // model can appear, so this is the visual proof for the collapsed state.
        {
            let (w, h) = (960.0f32, 1040.0f32);
            let mut cfg = Config::default();
            set_kind_collapsed(&mut cfg, store::ModuleKind::Cpu, true);
            set_kind_collapsed(&mut cfg, store::ModuleKind::Gpu, true);
            let mut app = App::with(cfg, Some("t".into()), TokenSource::Env, None);
            app.onboard = None;
            fake_state(&app, client::now_ms());
            let mut harness = egui_kittest::Harness::builder()
                .with_size(egui::vec2(w, h))
                .wgpu()
                .build_ui(|ui| {
                    style(ui.ctx());
                    ui.ctx().options_mut(|o| o.warn_on_id_clash = false);
                    app.draw(ui)
                });
            for _ in 0..4 {
                harness.step();
            }
            let img = harness.render().expect("render");
            let path = dir.join(format!("ebbtop-{w}x{h}-collapsed.png"));
            img.save(&path).expect("save");
            eprintln!("wrote {}", path.display());
        }
        // Workload roll-up pane and column, with container group rows.
        {
            let (w, h) = (1920.0f32, 1080.0f32);
            let now = client::now_ms();
            let mut app = App::with(Config::default(), Some("t".into()), TokenSource::Env, None);
            app.onboard = None;
            fake_state(&app, now);
            workload_rows(&app, now);
            let mut harness = egui_kittest::Harness::builder()
                .with_size(egui::vec2(w, h))
                .wgpu()
                .build_ui(|ui| {
                    style(ui.ctx());
                    // Debug-only id-clash warnings draw a glyph this machine's
                    // fonts lack, which aborts the snapshot instead of saving it.
                    ui.ctx().options_mut(|o| o.warn_on_id_clash = false);
                    app.draw(ui)
                });
            for _ in 0..4 {
                harness.step();
            }
            let img = harness.render().expect("render");
            let path = dir.join(format!("ebbtop-{w}x{h}-workloads.png"));
            img.save(&path).expect("save");
            eprintln!("wrote {}", path.display());
        }

        // ---- P3b: discovery list, pairing-code entry, Settings flow ------

        // An agent row, a version and an address: the discovered list.
        {
            let mut app = App::with(Config::default(), None, TokenSource::Missing, None);
            {
                let ob = app.onboard.as_mut().expect("wizard open");
                ob.discovery.agents = vec![
                    agent("host-lab", "0.2.8", "10.0.0.164", 45976),
                    agent("pi", "0.2.8", "10.0.0.22", 45976),
                ];
                ob.discovery.finished = true;
            }
            shot(&dir, "ebbtop-960x1040-onboard-discovered.png", app);
        }
        // The pairing-code step with a refusal: the code a host would reject,
        // and the E4 block that says what to do next.
        {
            let mut app = App::with(Config::default(), None, TokenSource::Missing, None);
            {
                let ob = app.onboard.as_mut().expect("wizard open");
                ob.name = "host-lab".into();
                ob.url = "ws://10.0.0.164:45976/ws".into();
                let mut p = Pairing::for_address("host-lab", "ws://10.0.0.164:45976/ws");
                // A fixture value, not a real code: no host minted it.
                p.code = "123456".into();
                p.error = Some(PairError::from_status(403, "invalid pairing code"));
                ob.pair = Some(p);
            }
            shot(&dir, "ebbtop-960x1040-onboard-pair.png", app);
        }
        // Settings > Sources: the same discovery and code flow for a new host.
        {
            let mut app = App::with(two_source_cfg(), Some("t".into()), TokenSource::Env, None);
            fake_state(&app, client::now_ms());
            app.settings_open = true;
            app.settings_tab = SettingsTab::Sources;
            app.pair_discovery.agents = vec![agent("host-lab", "0.2.8", "10.0.0.164", 45976)];
            app.pair_discovery.finished = true;
            app.pair_new = Some(Pairing::for_address("host-lab", "ws://10.0.0.164:45976/ws"));
            shot(&dir, "ebbtop-960x1040-settings-pair.png", app);
        }

        // ---- Themes (issue #40): one dashboard frame per shipped scheme ---
        // The palette is set before `shot` builds the harness, and `style()` in
        // the closure reads the active one, so each PNG is the real scheme.
        for b in crate::theme::BUILTIN {
            let mut app = App::with(Config::default(), Some("t".into()), TokenSource::Env, None);
            app.onboard = None;
            fake_state(&app, client::now_ms());
            // `App::with` seeds the palette from config (dark); switch to the
            // scheme this shot is for.
            crate::theme::set_active(b.palette, b.id == "light");
            shot(&dir, &format!("ebbtop-960x1040-theme-{}.png", b.id), app);
        }
        // The Theme pane itself, back on the default palette.
        {
            crate::theme::set_active(crate::theme::DARK, false);
            let mut app = App::with(Config::default(), Some("t".into()), TokenSource::Env, None);
            app.onboard = None;
            fake_state(&app, client::now_ms());
            app.settings_open = true;
            app.settings_tab = SettingsTab::Theme;
            shot(&dir, "ebbtop-960x1040-settings-theme.png", app);
        }
    }

    /// Microsoft Store listing screenshots, 1366x768 (the Store's desktop
    /// screenshot size). These are the four PNGs in docs/store-screenshots/:
    ///
    ///   EBBTOP_SHOT_DIR=$PWD/docs/store-screenshots \
    ///     cargo test -p ebbtop-gui store_screenshots -- --ignored
    ///
    /// All scenes are fixture-built (no live host, no real addresses or
    /// tokens). The dashboard and processes shots use fake_state, with
    /// workload_rows swapping in real cgroup paths for the workload view;
    /// the two pairing shots use the first-run wizard's discovery and
    /// code-entry states. The only wall-clock-dependent pixels are the
    /// "age" and sampled-at clock strings; a regeneration re-renders those,
    /// so PNG bytes differ between runs by exactly that line.
    #[test]
    #[ignore]
    fn store_screenshots() {
        let dir =
            std::path::PathBuf::from(std::env::var("EBBTOP_SHOT_DIR").expect("EBBTOP_SHOT_DIR"));
        let shot = |name: &str, mut app: App| {
            let mut harness = egui_kittest::Harness::builder()
                .with_size(egui::vec2(1366.0, 768.0))
                .wgpu()
                .build_ui(move |ui| {
                    style(ui.ctx());
                    // Debug-only id-clash warnings draw a glyph this machine's
                    // fonts lack, which aborts the snapshot instead of saving it.
                    ui.ctx().options_mut(|o| o.warn_on_id_clash = false);
                    app.draw(ui)
                });
            for _ in 0..4 {
                harness.step();
            }
            let img = harness.render().expect("render");
            let path = dir.join(name);
            img.save(&path).expect("save");
            eprintln!("wrote {}", path.display());
        };
        // 1. Live dashboard, the standard fixture. The fixture time carries
        //    +60 s of headroom: the age/stale math compares draw-time now_ms
        //    against the fixture stamp, and a software-rendered frame takes
        //    seconds to lay out, which would otherwise cross the 2 s STALE
        //    threshold and render a stale shot on a slow machine. With the
        //    offset the frame reads LIVE age 0.0s on any machine; the
        //    sampled-at clock in the shot reads a minute ahead of wall time,
        //    which is consistent with the fictional fixture data.
        {
            let mut app = App::with(Config::default(), Some("t".into()), TokenSource::Env, None);
            app.onboard = None;
            fake_state(&app, client::now_ms() + 60_000);
            shot("ebbtop-store-1366x768-dashboard.png", app);
        }
        // 2. Processes with real workload groups (workload_rows fixture),
        //    same age headroom as the dashboard shot.
        {
            let mut app = App::with(Config::default(), Some("t".into()), TokenSource::Env, None);
            app.onboard = None;
            let now = client::now_ms() + 60_000;
            fake_state(&app, now);
            workload_rows(&app, now);
            shot("ebbtop-store-1366x768-processes.png", app);
        }
        // 3. First-run wizard with a finished discovery scan.
        {
            let mut app = App::with(Config::default(), None, TokenSource::Missing, None);
            {
                let ob = app.onboard.as_mut().expect("wizard open");
                ob.discovery.agents = vec![
                    agent("host-lab", "0.3.0", "192.168.1.20", 45976),
                    agent("build-box", "0.3.0", "192.168.1.31", 45976),
                ];
                ob.discovery.finished = true;
            }
            shot("ebbtop-store-1366x768-pairing-discovered.png", app);
        }
        // 4. The pairing-code step on the wizard's manual path. A fixture
        //    value, not a real code: no host minted it.
        {
            let mut app = App::with(Config::default(), None, TokenSource::Missing, None);
            {
                let ob = app.onboard.as_mut().expect("wizard open");
                ob.name = "host-lab".into();
                ob.url = "ws://192.168.1.20:45976/ws".into();
                let mut p = Pairing::for_address("host-lab", "ws://192.168.1.20:45976/ws");
                p.code = "123456".into();
                ob.pair = Some(p);
            }
            shot("ebbtop-store-1366x768-pairing-code.png", app);
        }
        // 5. A selected process, so the detail inspector is on screen: command
        //    line, CPU time, cwd/exe, children, threads and the history graphs.
        //    `selected` drives the pane; the fixture supplies 4242's history, and
        //    `rich_detail` fills the facts a real agent reports so the listing
        //    never shows an empty row (0.0s CPU time, no cwd, no children).
        {
            let mut app = App::with(Config::default(), Some("t".into()), TokenSource::Env, None);
            app.onboard = None;
            let now = client::now_ms() + 60_000;
            fake_state(&app, now);
            workload_rows(&app, now);
            rich_detail(&app);
            app.selected = Some(4242);
            shot("ebbtop-store-1366x768-process-detail.png", app);
        }
        // 6-8. The three shipped UI languages, same dashboard scene, so each
        //    storefront lists screenshots in its own language. Config carries
        //    the locale; `App::with` resolves it at draw time.
        for (loc, suffix) in [
            (Locale::English, "en"),
            (Locale::ZhHansCn, "zh-cn"),
            (Locale::ZhHantTw, "zh-tw"),
        ] {
            let mut app = App::with(
                Config {
                    language: loc.id().to_string(),
                    ..Config::default()
                },
                Some("t".into()),
                TokenSource::Env,
                None,
            );
            app.onboard = None;
            let now = client::now_ms() + 60_000;
            fake_state(&app, now);
            workload_rows(&app, now);
            shot(
                &format!("ebbtop-store-1366x768-dashboard-{suffix}.png"),
                app,
            );
        }
        // 9. A pinned process, the 0.3.4 live-view surface: the row the user
        //    holds at the top of the table while everything re-sorts. No
        //    selected row, so the detail pane is absent and the table stays on
        //    screen at 768 px; the pin and its chip are what this shot is for.
        {
            let mut app = App::with(Config::default(), Some("t".into()), TokenSource::Env, None);
            app.onboard = None;
            let now = client::now_ms() + 60_000;
            fake_state(&app, now);
            workload_rows(&app, now);
            // Pin a row that exists in THIS fixture state, taken from the state
            // itself rather than a literal: workload_rows replaces the row set,
            // so a hardcoded pid renders as "pinned (gone)". Row index 2 is not
            // first under CPU sort, which is what makes the pin visible as a
            // move rather than as the default order.
            let pin = {
                let shared = app.shared();
                let st = shared.lock().unwrap();
                st.procs.as_ref().and_then(|p| {
                    p.rows
                        .get(2)
                        .or_else(|| p.rows.first())
                        .map(|r| (r.pid, r.start_time_ms))
                })
            };
            app.pinned = pin;
            assert!(pin.is_some(), "the pinned scene needs at least one row");
            shot("ebbtop-store-1366x768-pinned-process.png", app);
        }
        // 10. The zero-result discovery state with its coaching panel: the first
        //     screen a new user meets when nothing answers, which 0.3.4 learned
        //     to explain.
        {
            let mut app = App::with(Config::default(), None, TokenSource::Missing, None);
            {
                let ob = app.onboard.as_mut().expect("wizard open");
                ob.discovery.finished = true;
            }
            shot("ebbtop-store-1366x768-discovery-empty.png", app);
        }
        // 11-13. The process table in the same three languages.
        for (loc, suffix) in [
            (Locale::English, "en"),
            (Locale::ZhHansCn, "zh-cn"),
            (Locale::ZhHantTw, "zh-tw"),
        ] {
            let mut app = App::with(
                Config {
                    language: loc.id().to_string(),
                    ..Config::default()
                },
                Some("t".into()),
                TokenSource::Env,
                None,
            );
            app.onboard = None;
            let now = client::now_ms() + 60_000;
            fake_state(&app, now);
            workload_rows(&app, now);
            rich_detail(&app);
            app.selected = Some(4242);
            shot(
                &format!("ebbtop-store-1366x768-process-detail-{suffix}.png"),
                app,
            );
        }
    }

    /// CPU cost of one UI frame (layout + tessellation input, no GPU), 400 procs.
    /// cargo test --release -p ebbtop-gui frame_cost -- --ignored --nocapture
    #[test]
    #[ignore]
    fn frame_cost() {
        let mut app = App::with(Config::default(), Some("t".into()), TokenSource::Env, None);
        app.onboard = None;
        fake_state(&app, client::now_ms());
        let ctx = egui::Context::default();
        style(&ctx);
        let run = |app: &mut App| {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(960.0, 1040.0),
                )),
                ..Default::default()
            };
            let mut out = ctx.run_ui(input, |ui| app.draw(ui));
            out.textures_delta.clear();
            let prims = ctx.tessellate(out.shapes, 1.0);
            std::hint::black_box(prims);
        };
        for _ in 0..10 {
            run(&mut app);
        }
        let n = 200;
        let mut v: Vec<f64> = (0..n)
            .map(|_| {
                let t = std::time::Instant::now();
                run(&mut app);
                t.elapsed().as_secs_f64() * 1e3
            })
            .collect();
        v.sort_by(f64::total_cmp);
        eprintln!(
            "frame_cost_ms p50={:.2} p95={:.2} max={:.2} (n={n})",
            v[n / 2],
            v[n * 95 / 100],
            v[n - 1]
        );
    }

    /// Workloads pane and per-row workload column, rendered headlessly with
    /// real cgroup path shapes. Also covers the click-to-filter path
    /// (the filter state is what a click sets; the click itself is egui's).
    #[test]
    fn workloads_panel_groups_rows_and_filters_the_proc_table() {
        const PG_ID: &str = "65326a2caf20c491810c381f5b09e81c74c0fef5819e05ddd4205ec0335d25d7";
        const HS_ID: &str = "f2e4d8568a2bbe0a6d80e69459da094966a34b4695c4dc5488f09d440eb06db9";
        let mut app = App::with(Config::default(), None, TokenSource::Missing, None);
        let now = client::now_ms();
        let base = "/user.slice/user-1000.slice/user@1000.service/app.slice";
        let rows = vec![
            Process {
                pid: 1,
                name: "systemd".into(),
                cpu_usage: 0.1,
                mem_bytes: 1 << 20,
                user: "root".into(),
                state: "Sleeping".into(),
                start_time_ms: 1,
                cgroup: "/init.scope".into(),
                io_read_bps: None,
                io_write_bps: None,
                gpu: Vec::new(),
            },
            Process {
                pid: 2730,
                name: "postgres".into(),
                cpu_usage: 4.0,
                mem_bytes: 900 << 20,
                user: "100998".into(),
                state: "Sleeping".into(),
                start_time_ms: 2,
                cgroup: format!("{base}/atlas-db.service/libpod-payload-{PG_ID}"),
                io_read_bps: None,
                io_write_bps: None,
                gpu: Vec::new(),
            },
            Process {
                pid: 2727,
                name: "conmon".into(),
                cpu_usage: 0.5,
                mem_bytes: 3 << 20,
                user: "svc-user".into(),
                state: "Sleeping".into(),
                start_time_ms: 3,
                cgroup: format!("{base}/atlas-db.service/runtime"),
                io_read_bps: None,
                io_write_bps: None,
                gpu: Vec::new(),
            },
            Process {
                pid: 2920,
                name: "atlas-search-api".into(),
                cpu_usage: 1.0,
                mem_bytes: 700 << 20,
                user: "svc-user".into(),
                state: "Sleeping".into(),
                start_time_ms: 4,
                cgroup: format!("{base}/atlas-search.service/libpod-payload-{HS_ID}"),
                io_read_bps: None,
                io_write_bps: None,
                gpu: Vec::new(),
            },
            // Legacy agent row: no cgroup reported, belongs to the host group.
            Process {
                pid: 999,
                name: "legacy-proc".into(),
                cpu_usage: 0.0,
                mem_bytes: 2 << 20,
                user: "svc-user".into(),
                state: "Sleeping".into(),
                start_time_ms: 5,
                cgroup: String::new(),
                io_read_bps: None,
                io_write_bps: None,
                gpu: Vec::new(),
            },
        ];
        {
            let shared = app.shared();
            let mut s = shared.lock().unwrap();
            s.apply(Event::Connected, now);
            s.apply(
                Event::Processes {
                    p: Processes {
                        process_count: 5,
                        rows,
                        sampled_at_ms: now,
                    },
                    recv_ms: now,
                },
                now,
            );
        }
        let t = render(&mut app, 1600.0, 1000.0);
        assert!(
            t.iter().any(|x| x.contains("workloads")),
            "pane title missing: {t:?}"
        );
        assert!(
            t.iter().any(|x| x == "Workload"),
            "workload column header missing: {t:?}"
        );
        assert!(
            t.iter().any(|x| x.contains("atlas-db")),
            "atlas-db group missing: {t:?}"
        );
        assert!(
            t.iter().any(|x| x.contains("atlas-search")),
            "atlas-search group missing: {t:?}"
        );
        assert!(
            t.iter().any(|x| x.contains("init.scope")),
            "unit group missing: {t:?}"
        );
        assert!(
            t.iter().any(|x| x.contains("(host)")),
            "host group missing: {t:?}"
        );

        set_workload_filter(&mut app.cfg, Some("atlas-db.service"));
        let t2 = render(&mut app, 1600.0, 1000.0);
        assert!(
            t2.iter().any(|x| x.contains("2 of 5")),
            "workload filter not applied: {t2:?}"
        );
        assert!(
            t2.iter().any(|x| x.contains("workload: atlas-db")),
            "active chip missing: {t2:?}"
        );
        assert!(
            !t2.iter().any(|x| x.contains("atlas-search-api")),
            "unrelated row still listed: {t2:?}"
        );
    }

    /// Three groups whose memory, PID-count, CPU and label orders all differ,
    /// so a sort by the wrong field cannot pass by accident.
    ///
    /// | key | pids | cpu | mem |
    /// |---|---|---|---|
    /// | alpha | 2 | 1.0 | 300 MiB |
    /// | bravo | 3 | 9.0 | 100 MiB |
    /// | charlie | 1 | 5.0 | 200 MiB |
    fn sortable_workloads(app: &App, now: u64) {
        const ID: &str = "65326a2caf20c491810c381f5b09e81c74c0fef5819e05ddd4205ec0335d25d7";
        let base = "/user.slice/user-1000.slice/user@1000.service/app.slice";
        let mk = |pid: u32, name: &str, cg: String, cpu: f32, mem: u64| Process {
            pid,
            name: name.into(),
            cpu_usage: cpu,
            mem_bytes: mem,
            user: "svc-user".into(),
            state: "Sleeping".into(),
            start_time_ms: 1_700_000_000_000 + pid as u64,
            cgroup: cg,
            io_read_bps: None,
            io_write_bps: None,
            gpu: Vec::new(),
        };
        let rows = vec![
            mk(
                1001,
                "p-alpha-1",
                format!("{base}/alpha.service"),
                1.0,
                300 << 20,
            ),
            mk(
                1002,
                "p-alpha-2",
                format!("{base}/alpha.service/runtime"),
                0.0,
                0,
            ),
            mk(
                9001,
                "p-bravo-1",
                format!("{base}/bravo.service/libpod-payload-{ID}"),
                9.0,
                100 << 20,
            ),
            mk(9002, "p-bravo-2", format!("{base}/bravo.service"), 0.0, 0),
            mk(9003, "p-bravo-3", format!("{base}/bravo.service"), 0.0, 0),
            mk(
                7001,
                "p-charlie-1",
                format!("{base}/charlie.service"),
                5.0,
                200 << 20,
            ),
        ];
        let shared = app.shared();
        let mut s = shared.lock().unwrap();
        s.apply(Event::Connected, now);
        s.apply(
            Event::Processes {
                p: Processes {
                    process_count: rows.len() as u64,
                    rows,
                    sampled_at_ms: now,
                },
                recv_ms: now,
            },
            now,
        );
    }

    /// The three workload labels in draw order with their rects. The workloads
    /// pane is drawn above the process table, so the first three are its rows
    /// and the rest are the table's Workload cells.
    fn workload_cells(shapes: &[egui::epaint::ClippedShape]) -> Vec<(String, egui::Rect)> {
        fn walk(s: &egui::Shape, out: &mut Vec<(String, egui::Rect)>) {
            match s {
                egui::Shape::Text(t) => {
                    let txt = t.galley.text().to_string();
                    if matches!(txt.as_str(), "alpha" | "bravo" | "charlie") {
                        out.push((txt, t.visual_bounding_rect()));
                    }
                }
                egui::Shape::Vec(v) => v.iter().for_each(|x| walk(x, out)),
                _ => {}
            }
        }
        let mut out = vec![];
        shapes.iter().for_each(|c| walk(&c.shape, &mut out));
        out.sort_by(|a, b| {
            a.1.top()
                .total_cmp(&b.1.top())
                .then_with(|| a.1.left().total_cmp(&b.1.left()))
        });
        out
    }

    fn pane_order(shapes: &[egui::epaint::ClippedShape]) -> Vec<String> {
        workload_cells(shapes)
            .into_iter()
            .take(3)
            .map(|(t, _)| t)
            .collect()
    }

    fn proc_workload_column(shapes: &[egui::epaint::ClippedShape]) -> Vec<String> {
        workload_cells(shapes)
            .into_iter()
            .skip(3)
            .map(|(t, _)| t)
            .collect()
    }

    /// Click the header whose text starts with `prefix` (`nth` occurrence, so
    /// the workloads pane's Workload header and the table's can be aimed at
    /// separately) and return the frame after the click lands.
    fn click_header(
        ctx: &egui::Context,
        app: &mut App,
        w: f32,
        h: f32,
        prefix: &str,
        nth: usize,
    ) -> Vec<egui::epaint::ClippedShape> {
        let shapes = frame(ctx, app, w, h, vec![]);
        let centre = text_rects(&shapes)
            .into_iter()
            .filter(|(s, _)| s.starts_with(prefix))
            .nth(nth)
            .unwrap_or_else(|| panic!("no {prefix:?} header: {:?}", texts(&shapes)))
            .1
            .center();
        let btn = |pressed: bool| egui::Event::PointerButton {
            pos: centre,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: Default::default(),
        };
        frame(ctx, app, w, h, vec![egui::Event::PointerMoved(centre)]);
        frame(ctx, app, w, h, vec![btn(true)]);
        frame(ctx, app, w, h, vec![btn(false)]);
        // The click lands on the release frame, which still draws the old
        // order; read the frame after it.
        frame(ctx, app, w, h, vec![])
    }

    /// Issue #42: every Workloads header sorts the pane, a second click on the
    /// active header reverses it, and the glyph/accent follow the active key.
    /// The order is read from rendered text, and the click must not touch
    /// `workload_filter` (row clicks still filter; header clicks only sort).
    #[test]
    fn workload_headers_sort_the_pane_and_leave_the_filter_alone() {
        let mut app = App::with(Config::default(), Some("t".into()), TokenSource::Env, None);
        let now = client::now_ms();
        app.onboard = None;
        sortable_workloads(&app, now);
        let ctx = egui::Context::default();
        style(&ctx);
        let (w, h) = (1200.0f32, 1000.0f32);

        // Fresh launch: memory descending, exactly the order
        // `group_by_workload` produces, with the glyph on the active headers.
        let first = frame(&ctx, &mut app, w, h, vec![]);
        assert_eq!(pane_order(&first), ["alpha", "charlie", "bravo"]);
        let t = texts(&first);
        assert!(t.iter().any(|x| x == "RSS%▼"), "active RSS% header: {t:?}");
        assert!(t.iter().any(|x| x == "RSS▼"), "active RSS header: {t:?}");
        assert!(t.iter().any(|x| x == "Workload"), "inactive header: {t:?}");

        // Workload header: text defaults A-Z, second click reverses.
        let after = click_header(&ctx, &mut app, w, h, "Workload", 0);
        assert_eq!(pane_order(&after), ["alpha", "bravo", "charlie"]);
        assert!(texts(&after).iter().any(|x| x == "Workload▲"));
        let after = click_header(&ctx, &mut app, w, h, "Workload", 0);
        assert_eq!(pane_order(&after), ["charlie", "bravo", "alpha"]);
        assert!(texts(&after).iter().any(|x| x == "Workload▼"));

        // PIDs: numbers default high-first.
        let after = click_header(&ctx, &mut app, w, h, "PIDs", 0);
        assert_eq!(pane_order(&after), ["bravo", "alpha", "charlie"]);
        assert!(texts(&after).iter().any(|x| x == "PIDs▼"));

        // CPU%: high-first, then reversed.
        let after = click_header(&ctx, &mut app, w, h, "CPU%", 0);
        assert_eq!(pane_order(&after), ["bravo", "charlie", "alpha"]);
        let after = click_header(&ctx, &mut app, w, h, "CPU%", 0);
        assert_eq!(pane_order(&after), ["alpha", "charlie", "bravo"]);
        assert!(texts(&after).iter().any(|x| x == "CPU%▲"));

        // RSS% and RSS are one key: clicking either sorts on the RSS sum, both
        // headers carry the glyph, and the CPU header goes plain again.
        let after = click_header(&ctx, &mut app, w, h, "RSS%", 0);
        assert_eq!(pane_order(&after), ["alpha", "charlie", "bravo"]);
        let t = texts(&after);
        assert!(t.iter().any(|x| x == "RSS%▼"), "RSS% follows RSS: {t:?}");
        assert!(t.iter().any(|x| x == "RSS▼"), "RSS header: {t:?}");
        // The pane's CPU header is the first CPU% text and must be plain.
        let cpu_header = t
            .iter()
            .find(|x| x.starts_with("CPU%"))
            .cloned()
            .unwrap_or_default();
        assert_eq!(cpu_header, "CPU%", "the workloads CPU header must be plain");

        let wl = module_of(&app.cfg, store::ModuleKind::Workloads);
        assert_eq!(wl.filter, None, "a header click must not filter the table");
        assert_eq!(
            wl_sort_preset(&wl),
            (view::WorkloadSortKey::Mem, true),
            "memory sorts high-first"
        );
    }

    /// The process table's Workload column sorts too (issue #42, item 5):
    /// text A-Z by `workload_label`, reversed on a second click, with the
    /// table's own sort state.
    #[test]
    fn process_workload_column_sorts_by_label() {
        let mut app = App::with(Config::default(), Some("t".into()), TokenSource::Env, None);
        let now = client::now_ms();
        app.onboard = None;
        sortable_workloads(&app, now);
        let ctx = egui::Context::default();
        style(&ctx);
        let (w, h) = (1200.0f32, 1000.0f32);
        frame(&ctx, &mut app, w, h, vec![]);

        // The workloads pane draws its own Workload header first, so the
        // table's is the second occurrence of that text.
        let after = click_header(&ctx, &mut app, w, h, "Workload", 1);
        let pt = module_of(&app.cfg, store::ModuleKind::ProcessTable);
        assert_eq!(proc_sort_preset(&pt), (SortKey::Workload, false));
        assert!(!proc_sort_preset(&pt).1, "text defaults A-Z");
        assert_eq!(
            proc_workload_column(&after),
            ["alpha", "alpha", "bravo", "bravo", "bravo", "charlie"],
            "the table must order by workload label, pid tiebreak inside a group"
        );

        let after = click_header(&ctx, &mut app, w, h, "Workload", 1);
        let pt = module_of(&app.cfg, store::ModuleKind::ProcessTable);
        assert!(proc_sort_preset(&pt).1, "second click reverses");
        assert_eq!(
            proc_workload_column(&after),
            ["charlie", "bravo", "bravo", "bravo", "alpha", "alpha"]
        );
    }

    /// Issue #42, narrow layout: below 640 px the Mem column is hidden, and the
    /// visible headers still sort. Nothing is pinned to the missing column, so
    /// the pane keeps working with four columns.
    #[test]
    fn workload_sort_works_in_the_narrow_layout() {
        let mut app = App::with(Config::default(), Some("t".into()), TokenSource::Env, None);
        let now = client::now_ms();
        app.onboard = None;
        sortable_workloads(&app, now);
        let ctx = egui::Context::default();
        style(&ctx);
        // Narrow but tall: width under the 640 px breakpoint, height above the
        // 240 px bail so the pane is drawn at all.
        let (w, h) = (520.0f32, 1000.0f32);

        let first = frame(&ctx, &mut app, w, h, vec![]);
        let t = texts(&first);
        // The full "RSS" header is hidden with its column; "RSS%▼" is a
        // different string, so the exact-match checks stay unambiguous.
        assert!(
            !t.iter().any(|x| x == "RSS" || x == "RSS▼" || x == "RSS▲"),
            "the RSS column must be hidden at 520 px: {t:?}"
        );
        assert_eq!(pane_order(&first), ["alpha", "charlie", "bravo"]);

        // The default key is Mem, whose own column is hidden here; RSS% shares
        // that key, so it carries the glyph and the order still reads as
        // RSS-descending.
        assert!(
            t.iter().any(|x| x == "RSS%▼"),
            "the memory key must still show on RSS%: {t:?}"
        );
        let after = click_header(&ctx, &mut app, w, h, "Workload", 0);
        assert_eq!(pane_order(&after), ["alpha", "bravo", "charlie"]);
        let after = click_header(&ctx, &mut app, w, h, "CPU%", 0);
        assert_eq!(pane_order(&after), ["bravo", "charlie", "alpha"]);
        assert_eq!(
            module_of(&app.cfg, store::ModuleKind::Workloads).filter,
            None
        );
    }

    /// Issue 58: the roll-up's memory columns are labelled as an RSS sum, and
    /// the two visible processes in one boundary plus one outside it must read
    /// as: the sum of the two inside, sorted biggest-memory-first, with the
    /// third in its own group. The heading and the memory headers carry the
    /// explanation, so a reader can tell the number apart from the container
    /// runtime's own accounting without leaving the UI.
    #[test]
    fn workload_rss_sum_is_labelled_and_sums_only_its_own_boundary() {
        let mut app = App::with(Config::default(), Some("t".into()), TokenSource::Env, None);
        let now = client::now_ms();
        app.onboard = None;
        let base = "/user.slice/user-4242.slice/user@4242.service/app.slice";
        let mk = |pid: u32, name: &str, cg: String, mem: u64| Process {
            pid,
            name: name.into(),
            cpu_usage: 1.0,
            mem_bytes: mem,
            user: "alex".into(),
            state: "Sleeping".into(),
            start_time_ms: 1_700_000_000_000 + pid as u64,
            cgroup: cg,
            io_read_bps: None,
            io_write_bps: None,
            gpu: Vec::new(),
        };
        let rows = vec![
            // Two processes inside demo-db.service: 300 MiB + 100 MiB.
            mk(2001, "db-1", format!("{base}/demo-db.service"), 300 << 20),
            mk(
                2002,
                "conmon",
                format!("{base}/demo-db.service/runtime"),
                100 << 20,
            ),
            // One process outside it, in its own unit: 700 MiB, the biggest.
            mk(2003, "api", format!("{base}/demo-api.service"), 700 << 20),
        ];
        {
            let shared = app.shared();
            let mut s = shared.lock().unwrap();
            s.apply(Event::Connected, now);
            // A real host total, so the RSS% column is a percentage rather than
            // the degenerate `mem_total == 0` fallback.
            s.apply(
                Event::Metrics {
                    m: Metrics {
                        sampled_at_ms: now,
                        cpu_total: 10.0,
                        cpu_per_core: vec![10.0; 4],
                        mem_total: 4 << 30,
                        mem_used: 2 << 30,
                        swap_total: 0,
                        swap_used: 0,
                        hostname: "demo-host".into(),
                        cpu_temp_c: None,
                        disks: vec![],
                        networks: vec![],
                        gpus: None,
                        load_avg: None,
                        cpu_model: None,
                        uptime_s: None,
                        disk_io: vec![],
                        agent_version: None,
                        boot_nonce: None,
                        arch: None,
                    },
                    recv_ms: now,
                },
                now,
            );
            s.apply(
                Event::Processes {
                    p: Processes {
                        process_count: rows.len() as u64,
                        rows,
                        sampled_at_ms: now,
                    },
                    recv_ms: now,
                },
                now,
            );
        }
        // The aggregation itself is unchanged: two groups, the 700 MiB unit
        // first, the 400 MiB two-process sum second.
        {
            let shared = app.shared();
            let s = shared.lock().unwrap();
            assert_eq!(s.workloads.len(), 2, "one group per boundary");
            assert_eq!(s.workloads[0].key, "demo-api.service");
            assert_eq!(s.workloads[0].mem_bytes, 700 << 20);
            assert_eq!(s.workloads[0].pids, 1);
            assert_eq!(s.workloads[1].key, "demo-db.service");
            assert_eq!(s.workloads[1].mem_bytes, 400 << 20);
            assert_eq!(s.workloads[1].pids, 2);
        }

        let ctx = egui::Context::default();
        style(&ctx);
        let first = frame(&ctx, &mut app, 1200.0, 1000.0, vec![]);
        let t = texts(&first);
        // The heading keeps its short title (a longer note would run under a
        // centred Settings window); the explanation is its hover text, proved
        // by `workload_rss_tooltip_explains_the_sum_on_hover`.
        assert!(
            t.iter().any(|x| x.starts_with("v workloads")),
            "the roll-up heading changed: {t:?}"
        );
        // The roll-up's memory columns are RSS; the process table keeps MEM%,
        // because one process's memory is not a boundary sum.
        assert!(t.iter().any(|x| x == "RSS%▼"), "roll-up RSS% header: {t:?}");
        assert!(t.iter().any(|x| x == "RSS▼"), "roll-up RSS header: {t:?}");
        assert!(
            t.iter().any(|x| x == "MEM%" || x == "MEM%▼"),
            "the process table lost its MEM% column: {t:?}"
        );
        // Both group totals are painted, biggest first, and the shared helper
        // formats the sum the way every other byte count is formatted. The
        // group order is read from the roll-up rows only: stop at the pane's
        // bottom, because the process table below repeats the workload labels.
        let pane_bottom = text_rects(&first)
            .into_iter()
            .find(|(t, _)| t == "v proc")
            .map(|(_, r)| r.top())
            .expect("the process table title must be painted");
        let mut labelled: Vec<(f32, String)> = text_rects(&first)
            .into_iter()
            .filter(|(t, r)| r.top() < pane_bottom && (t == "demo-api" || t == "demo-db"))
            .map(|(t, r)| (r.top(), t))
            .collect();
        labelled.sort_by(|a, b| a.0.total_cmp(&b.0));
        let order: Vec<String> = labelled.into_iter().map(|(_, t)| t).collect();
        assert_eq!(
            order,
            ["demo-api", "demo-db"],
            "groups must read biggest-RSS first: {t:?}"
        );
        // The RSS% cell is a share of host memory: 700 MiB of 4 GiB is 17.1%.
        assert!(
            t.iter().any(|x| x == " 17.1"),
            "the biggest group's RSS% is missing: {t:?}"
        );
        assert!(
            t.iter().any(|x| x == "  9.8"),
            "the two-process group's RSS% (400 MiB of 4 GiB) is missing: {t:?}"
        );
        // The roll-up's memory cells carry the SUMS: 700 MiB for the single
        // process outside, 400 MiB for the two inside (300 + 100), formatted by
        // the shared helper every other byte count uses.
        let rollup_cells: Vec<String> = text_rects(&first)
            .into_iter()
            .filter(|(_, r)| r.top() < pane_bottom)
            .map(|(t, _)| t)
            .collect();
        assert!(
            rollup_cells.iter().any(|x| x == &view::bytes(700 << 20)),
            "the outside process's group total is missing: {rollup_cells:?}"
        );
        assert!(
            rollup_cells.iter().any(|x| x == &view::bytes(400 << 20)),
            "the two-process sum is missing: {rollup_cells:?}"
        );
        // ... and the pane never prints a single member's bytes as a total: the
        // members' own 300 MiB / 100 MiB appear only in the process table below.
        assert!(
            !rollup_cells.iter().any(|x| x == &view::bytes(300 << 20)),
            "a member's own bytes leaked as a group total: {rollup_cells:?}"
        );
        assert!(
            !rollup_cells.iter().any(|x| x == &view::bytes(100 << 20)),
            "a member's own bytes leaked as a group total: {rollup_cells:?}"
        );
    }

    /// Issue 58: the memory headers' tooltip is the explanation, and it is
    /// reachable with a real hover (the same pattern as the age chip), in every
    /// locale. It also lands in the AccessKit description, so a screen reader
    /// gets it without a pointer.
    #[test]
    fn workload_rss_tooltip_explains_the_sum_on_hover() {
        use crate::app::tests::a11y::Walk;
        use crate::l10n::{self, Key, Locale};
        for loc in Locale::ALL {
            let mut app = App::with(
                Config {
                    language: loc.id().to_string(),
                    ..Config::default()
                },
                Some("t".into()),
                TokenSource::Env,
                None,
            );
            app.onboard = None;
            let now = client::now_ms();
            sortable_workloads(&app, now);
            let mut w = Walk::new();
            let f = w.settle(&mut app, (1200.0, 1000.0));
            let want = l10n::text(loc, Key::HoverWorkloadRss);
            // The two memory headers carry the description, not just the words.
            let described: Vec<&str> = f
                .nodes
                .iter()
                .filter(|n| n.name().is_some_and(|s| s.starts_with("RSS")))
                .filter_map(|n| n.description.as_deref())
                .collect();
            assert_eq!(
                described.len(),
                2,
                "{loc}: both RSS headers must carry the description: {:?}",
                f.tree_text()
            );
            for d in described {
                assert_eq!(d, want, "{loc}: the header description changed");
            }
            // The pane heading carries it too, so the meaning is reachable
            // before a reader works out which column to hover.
            let heading = f
                .nodes
                .iter()
                .find(|n| {
                    n.name().is_some_and(|s| {
                        s.starts_with("v ") && s.contains(l10n::text(loc, Key::PanelTitleWorkloads))
                    })
                })
                .unwrap_or_else(|| panic!("{loc}: no workloads heading in the tree"));
            assert_eq!(
                heading.description.as_deref(),
                Some(want),
                "{loc}: the heading lost its RSS description"
            );
            // A real hover paints it, with tooltips forced on.
            let mut walk = Walk::new();
            walk.ctx.all_styles_mut(|s| {
                s.interaction.tooltip_delay = 0.0;
                s.interaction.show_tooltips_only_when_still = false;
            });
            let f = walk.settle(&mut app, (1200.0, 1000.0));
            let header = f
                .shapes
                .iter()
                .filter_map(|c| match &c.shape {
                    egui::Shape::Text(t) => {
                        let s = t.galley.text().to_string();
                        s.starts_with("RSS").then(|| (s, t.visual_bounding_rect()))
                    }
                    _ => None,
                })
                .next()
                .unwrap_or_else(|| panic!("{loc}: no RSS header painted"));
            let pos = header.1.center();
            walk.frame(
                &mut app,
                (1200.0, 1000.0),
                vec![egui::Event::PointerMoved(pos)],
            );
            let painted = walk.frame(&mut app, (1200.0, 1000.0), vec![]);
            assert!(
                painted.texts.iter().any(|t| t.contains(want)),
                "{loc}: hovering the RSS header painted no explanation: {:?}",
                painted.texts
            );
        }
    }

    /// WS3: the VRAM meter's hover is the definition of its number. NVML v1
    /// `used` includes the driver-reserved pool, so it can read higher than
    /// `nvidia-smi`'s "Used"; the value is unchanged and the explanation
    /// lands in the AccessKit description, in every locale.
    #[test]
    fn vram_meter_hover_explains_the_definition_in_every_locale() {
        use crate::app::tests::a11y::Walk;
        use crate::l10n::{self, Key, Locale};
        for loc in Locale::ALL {
            let mut app = App::with(
                Config {
                    language: loc.id().to_string(),
                    ..Config::default()
                },
                Some("t".into()),
                TokenSource::Env,
                None,
            );
            app.onboard = None;
            let now = client::now_ms();
            fake_state(&app, now);
            let mut w = Walk::new();
            let f = w.settle(&mut app, (1200.0, 1040.0));
            let label = l10n::text(loc, Key::MeterVram);
            let prefix = format!("{label}: ");
            let nodes: Vec<_> = f
                .nodes
                .iter()
                .filter(|n| n.value.as_deref().is_some_and(|v| v.starts_with(&prefix)))
                .collect();
            assert_eq!(
                nodes.len(),
                1,
                "{loc}: expected exactly one painted VRAM meter: {:?}",
                f.tree_text()
            );
            let node = nodes[0];
            assert!(
                node.value
                    .as_deref()
                    .is_some_and(|v| v.starts_with(&prefix)),
                "{loc}: VRAM meter value lost its localized label: {:?}",
                node.value
            );
            assert_eq!(
                node.description.as_deref(),
                Some(l10n::text(loc, Key::HoverVram)),
                "{loc}: VRAM meter must carry the HoverVram description"
            );
        }
    }

    /// Issue #106: the IO column headers *are* the help. The roll-up's two must
    /// say the sum covers the readable rows only (a permission gap reads as a
    /// floor), and the process table's two must say what the counter is:
    /// block-layer bytes the process caused, not device throughput and not
    /// syscall bytes. Both halves, every locale, from the AccessKit description
    /// a screen reader announces — not just from the key table.
    #[test]
    fn io_headers_carry_their_explanations_in_every_locale() {
        use crate::app::tests::a11y::Walk;
        use crate::l10n::{self, Key, Locale};
        for loc in Locale::ALL {
            let mut app = App::with(
                Config {
                    language: loc.id().to_string(),
                    ..Config::default()
                },
                Some("t".into()),
                TokenSource::Env,
                None,
            );
            app.onboard = None;
            let now = client::now_ms();
            sortable_workloads(&app, now);
            // The mode this test stands for, stated rather than inherited:
            // 0.5.0 shipped the IO rate fields, so a 0.5.0 agent keeps both
            // columns and this fixture pins that mode. It is neither the
            // unknown-version mode (process rows alone leave the version
            // unreadable) nor the pre-I/O mode; those two are pinned by
            // `an_unreadable_agent_version_keeps_the_io_columns` and
            // `a_pre_io_agent_gets_no_io_columns_in_the_wide_layout`. Every
            // rate here is `None`, so keeping the columns means four em-dash
            // cells, which is exactly the current-agent-unavailable case.
            agent_version_state(&app, now, Some("0.5.0"));
            let mut w = Walk::new();
            let f = w.settle(&mut app, (1200.0, 1000.0));
            let read = l10n::text(loc, Key::ColIoRead);
            let write = l10n::text(loc, Key::ColIoWrite);
            let roll_up = l10n::text(loc, Key::HoverWorkloadIo);
            let per_row = l10n::text(loc, Key::IoRateHover);
            let mut described: Vec<String> = Vec::new();
            for n in &f.nodes {
                let Some(name) = n.name() else { continue };
                if name.starts_with(read) || name.starts_with(write) {
                    described.push(n.description.clone().unwrap_or_default());
                }
            }
            assert_eq!(
                described.iter().filter(|d| *d == roll_up).count(),
                2,
                "{loc}: both roll-up IO headers must label the readable-rows sum: {:?}",
                f.tree_text()
            );
            assert_eq!(
                described.iter().filter(|d| *d == per_row).count(),
                2,
                "{loc}: both process-table IO headers must explain the counter: {:?}",
                f.tree_text()
            );
            assert_eq!(
                described.len(),
                4,
                "{loc}: a 0.5.0 agent keeps both IO headers in both tables: {:?}",
                f.tree_text()
            );
        }
    }

    /// A `Metrics` frame carrying only what the IO column gate reads, so a
    /// fixture states which agent it stands for. Process rows alone leave
    /// `agent_version` unknown, and that is a mode of its own (the columns
    /// stay), so every fixture here says which of the three it means.
    fn agent_version_state(app: &App, now: u64, version: Option<&str>) {
        let shared = app.shared();
        let mut s = shared.lock().unwrap();
        s.apply(
            Event::Metrics {
                m: Metrics {
                    sampled_at_ms: now,
                    cpu_total: 10.0,
                    cpu_per_core: vec![10.0; 4],
                    mem_total: 4 << 30,
                    mem_used: 2 << 30,
                    swap_total: 0,
                    swap_used: 0,
                    hostname: "demo-host".into(),
                    cpu_temp_c: None,
                    disks: vec![],
                    networks: vec![],
                    gpus: None,
                    load_avg: None,
                    uptime_s: None,
                    disk_io: vec![],
                    cpu_model: None,
                    agent_version: version.map(str::to_string),
                    boot_nonce: None,
                    arch: None,
                },
                recv_ms: now,
            },
            now,
        );
    }

    /// A `Metrics` + `Processes` fixture for the GPU columns (issue #143):
    /// the version and the `gpus` list are stated separately from the row
    /// GPU samples, because the three gates read different fields.
    fn gpu_state(
        app: &App,
        now: u64,
        version: Option<&str>,
        gpus: Option<Vec<GpuMetrics>>,
        rows: Vec<Process>,
    ) {
        let shared = app.shared();
        let mut s = shared.lock().unwrap();
        s.apply(Event::Connected, now);
        s.apply(
            Event::Metrics {
                m: Metrics {
                    sampled_at_ms: now,
                    cpu_total: 10.0,
                    cpu_per_core: vec![10.0; 4],
                    mem_total: 4 << 30,
                    mem_used: 2 << 30,
                    swap_total: 0,
                    swap_used: 0,
                    hostname: "demo-host".into(),
                    cpu_temp_c: None,
                    disks: vec![],
                    networks: vec![],
                    gpus,
                    load_avg: None,
                    uptime_s: None,
                    disk_io: vec![],
                    cpu_model: None,
                    agent_version: version.map(str::to_string),
                    boot_nonce: None,
                    arch: None,
                },
                recv_ms: now,
            },
            now,
        );
        s.apply(
            Event::Processes {
                p: Processes {
                    process_count: rows.len() as u64,
                    rows,
                    sampled_at_ms: now,
                },
                recv_ms: now,
            },
            now,
        );
    }

    fn gpu_row(pid: u32, cpu: f32, gpu: Vec<ProcessGpu>) -> Process {
        Process {
            pid,
            name: format!("gpu-row-{pid}"),
            cpu_usage: cpu,
            mem_bytes: 1 << 20,
            user: "svc-user".into(),
            state: "Sleeping".into(),
            start_time_ms: 1_700_000_000_000 + pid as u64,
            cgroup: String::new(),
            io_read_bps: None,
            io_write_bps: None,
            gpu,
        }
    }

    fn one_gpu(device: u32, sm: Option<f32>, vram: Option<u64>) -> Vec<ProcessGpu> {
        vec![ProcessGpu {
            device_index: device,
            sm_pct: sm,
            mem_pct: None,
            vram_bytes: vram,
        }]
    }

    fn gpu_header_names(f: &crate::app::tests::a11y::Frame, loc: Locale) -> Vec<String> {
        use crate::l10n;
        let g = l10n::text(loc, Key::ColGpuPct);
        let v = l10n::text(loc, Key::ColVram);
        // Headers are clickable Labels; the GPU panel's VRAM meter is a
        // non-clickable node whose value also starts with `VRAM`.
        f.nodes
            .iter()
            .filter(|n| n.click && n.role == egui::Role::Label)
            .filter_map(|n| n.name())
            .filter(|n| n.starts_with(g) || n.starts_with(v))
            .map(str::to_string)
            .collect()
    }

    fn gpu_gpu() -> Vec<GpuMetrics> {
        vec![GpuMetrics {
            name: "NVIDIA GeForce GTX 1650".into(),
            utilization_gpu_pct: 37,
            mem_used_bytes: 1 << 30,
            mem_total_bytes: 4 << 30,
            temperature_c: Some(56.0),
            index: 0,
        }]
    }

    /// Issue #143: an agent predating per-process GPU samples (0.6.0) gets
    /// no GPU columns, even when the host reports a GPU and rows carry
    /// samples; the gating version shows them.
    #[test]
    fn gpu_columns_hidden_for_an_old_agent() {
        use crate::app::tests::a11y::Walk;
        for (version, want) in [("0.5.9", false), ("0.6.0", true)] {
            let mut app = App::with(Config::default(), Some("t".into()), TokenSource::Env, None);
            app.onboard = None;
            let now = client::now_ms();
            gpu_state(
                &app,
                now,
                Some(version),
                Some(gpu_gpu()),
                vec![gpu_row(1, 1.0, one_gpu(0, Some(42.5), Some(1536)))],
            );
            let mut w = Walk::new();
            let f = w.settle(&mut app, (1200.0, 1000.0));
            let headers = gpu_header_names(&f, Locale::English);
            assert_eq!(
                headers.len(),
                if want { 2 } else { 0 },
                "{version}: GPU headers must be {}: {:?}",
                if want { "shown" } else { "hidden" },
                f.tree_text()
            );
        }
    }

    /// Issue #143: a host reporting no GPU (absent or empty `gpus`) gets no
    /// GPU columns at the gating version; a non-empty list shows them.
    #[test]
    fn gpu_columns_hidden_when_the_host_reports_no_gpu() {
        use crate::app::tests::a11y::Walk;
        for (label, gpus, want) in [
            ("none", None, false),
            ("empty", Some(vec![]), false),
            ("present", Some(gpu_gpu()), true),
        ] {
            let mut app = App::with(Config::default(), Some("t".into()), TokenSource::Env, None);
            app.onboard = None;
            let now = client::now_ms();
            gpu_state(
                &app,
                now,
                Some("0.6.0"),
                gpus,
                vec![gpu_row(1, 1.0, one_gpu(0, Some(42.5), Some(1536)))],
            );
            let mut w = Walk::new();
            let f = w.settle(&mut app, (1200.0, 1000.0));
            assert_eq!(
                gpu_header_names(&f, Locale::English).len(),
                if want { 2 } else { 0 },
                "{label}: GPU headers must be {}: {:?}",
                if want { "shown" } else { "hidden" },
                f.tree_text()
            );
        }
    }

    /// Issue #143: the narrow layout (< 640 px) keeps the pre-GPU columns;
    /// 480x420 is unchanged. The wide layout shows both columns.
    #[test]
    fn gpu_columns_hidden_at_narrow() {
        use crate::app::tests::a11y::Walk;
        let mut app = App::with(Config::default(), Some("t".into()), TokenSource::Env, None);
        app.onboard = None;
        let now = client::now_ms();
        fake_state(&app, now); // 0.6.0 + gpus + GPU rows
        let mut w = Walk::new();
        let narrow = w.settle(&mut app, (480.0, 420.0));
        assert!(
            gpu_header_names(&narrow, Locale::English).is_empty(),
            "480x420 must keep the pre-#143 columns: {:?}",
            narrow.tree_text()
        );
        let wide = w.settle(&mut app, (1200.0, 1000.0));
        assert_eq!(
            gpu_header_names(&wide, Locale::English).len(),
            2,
            "the wide layout must show both GPU headers: {:?}",
            wide.tree_text()
        );
    }

    /// Issue #143: shown otherwise — dominant SM at one decimal, summed
    /// VRAM via the bytes formatter, and `–` for a row with no sample.
    #[test]
    fn gpu_columns_show_values_and_a_dash_for_absent_rows() {
        use crate::app::tests::a11y::Walk;
        let mut app = App::with(Config::default(), Some("t".into()), TokenSource::Env, None);
        app.onboard = None;
        let now = client::now_ms();
        gpu_state(
            &app,
            now,
            Some("0.6.0"),
            Some(gpu_gpu()),
            vec![
                // Dominant SM is the second device; VRAM sums both.
                gpu_row(
                    1,
                    1.0,
                    vec![
                        ProcessGpu {
                            device_index: 0,
                            sm_pct: Some(12.0),
                            mem_pct: None,
                            vram_bytes: Some(1024),
                        },
                        ProcessGpu {
                            device_index: 1,
                            sm_pct: Some(42.5),
                            mem_pct: None,
                            vram_bytes: Some(512),
                        },
                    ],
                ),
                gpu_row(2, 0.5, Vec::new()),
            ],
        );
        let mut w = Walk::new();
        let f = w.settle(&mut app, (1200.0, 1000.0));
        assert_eq!(
            gpu_header_names(&f, Locale::English).len(),
            2,
            "{:?}",
            f.tree_text()
        );
        assert!(
            f.texts.iter().any(|t| t == "42.5%"),
            "dominant SM: {:?}",
            f.texts
        );
        assert!(
            f.texts.iter().any(|t| t == "1.5 KiB"),
            "summed VRAM: {:?}",
            f.texts
        );
        assert!(
            f.texts.iter().any(|t| t == "—"),
            "absent row must read –: {:?}",
            f.texts
        );
    }

    /// Issue #143: both headers carry their hover explanations in every
    /// locale, from the AccessKit description a screen reader announces.
    #[test]
    fn gpu_headers_carry_their_explanations_in_every_locale() {
        use crate::app::tests::a11y::Walk;
        use crate::l10n::{self, Key, Locale};
        for loc in Locale::ALL {
            let mut app = App::with(
                Config {
                    language: loc.id().to_string(),
                    ..Config::default()
                },
                Some("t".into()),
                TokenSource::Env,
                None,
            );
            app.onboard = None;
            let now = client::now_ms();
            gpu_state(
                &app,
                now,
                Some("0.6.0"),
                Some(gpu_gpu()),
                vec![gpu_row(1, 1.0, one_gpu(0, Some(42.5), Some(1536)))],
            );
            let mut w = Walk::new();
            let f = w.settle(&mut app, (1200.0, 1000.0));
            let g = l10n::text(loc, Key::ColGpuPct);
            let v = l10n::text(loc, Key::ColVram);
            let mut described: Vec<String> = Vec::new();
            for n in &f.nodes {
                if !n.click || n.role != egui::Role::Label {
                    continue;
                }
                let Some(name) = n.name() else { continue };
                if name.starts_with(g) || name.starts_with(v) {
                    described.push(n.description.clone().unwrap_or_default());
                }
            }
            assert_eq!(
                described
                    .iter()
                    .filter(|d| *d == l10n::text(loc, Key::GpuHover))
                    .count(),
                1,
                "{loc}: the GPU% header must carry GpuHover: {:?}",
                f.tree_text()
            );
            assert_eq!(
                described
                    .iter()
                    .filter(|d| *d == l10n::text(loc, Key::VramHover))
                    .count(),
                1,
                "{loc}: the VRAM header must carry VramHover: {:?}",
                f.tree_text()
            );
            assert_eq!(
                described.len(),
                2,
                "{loc}: exactly two GPU headers: {:?}",
                f.tree_text()
            );
        }
    }

    /// Issue #143: both keys sort high-first by default, with absent rows
    /// last, and the header glyph follows the active key. Keyboard path, as
    /// for the other header sorts (Space on a focused header).
    #[test]
    fn gpu_headers_sort_high_first_with_absent_rows_last() {
        use crate::app::tests::a11y::Walk;
        let mut app = App::with(Config::default(), Some("t".into()), TokenSource::Env, None);
        app.onboard = None;
        let now = client::now_ms();
        gpu_state(
            &app,
            now,
            Some("0.6.0"),
            Some(gpu_gpu()),
            vec![
                gpu_row(1, 1.0, one_gpu(0, Some(5.0), Some(10))),
                gpu_row(2, 1.0, Vec::new()),
                gpu_row(3, 1.0, one_gpu(0, Some(50.0), Some(20))),
            ],
        );
        let mut w = Walk::new();
        w.settle(&mut app, (1200.0, 1000.0));
        let row_order = |f: &crate::app::tests::a11y::Frame| -> Vec<String> {
            let mut named: Vec<(String, egui::Rect)> = text_rects(&f.shapes)
                .into_iter()
                .filter(|(s, _)| s.starts_with("gpu-row-"))
                .collect();
            named.sort_by(|a, b| a.1.top().total_cmp(&b.1.top()));
            named.into_iter().map(|(s, _)| s).collect()
        };
        let space = || egui::Event::Key {
            key: egui::Key::Space,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Default::default(),
        };
        // GPU%: 50 (pid 3) first, then 5 (pid 1), absent (pid 2) last.
        let (_, f) = w
            .focus_matching(&mut app, (1200.0, 1000.0), 60, |n| {
                n.name() == Some("GPU%") && n.click
            })
            .expect("the GPU% header must be Tab-reachable");
        assert!(
            f.focus().is_some_and(|n| n.name() == Some("GPU%")),
            "focus must land on GPU%"
        );
        w.frame(&mut app, (1200.0, 1000.0), vec![space()]);
        let after = w.frame(&mut app, (1200.0, 1000.0), vec![]);
        assert_eq!(
            proc_sort_preset(&module_of(&app.cfg, store::ModuleKind::ProcessTable)),
            (SortKey::Gpu, true),
            "GPU% must default to high-first"
        );
        assert!(
            after.texts.iter().any(|t| t == "GPU%▼"),
            "the glyph must follow GPU%: {:?}",
            after.texts
        );
        assert_eq!(
            row_order(&after),
            ["gpu-row-3", "gpu-row-1", "gpu-row-2"],
            "GPU% desc: highest first, absent last"
        );
        // VRAM: 20, 10, absent — same order here, high-first.
        let (_, f) = w
            .focus_matching(&mut app, (1200.0, 1000.0), 60, |n| {
                n.name() == Some("VRAM") && n.click
            })
            .expect("the VRAM header must be Tab-reachable");
        assert!(
            f.focus().is_some_and(|n| n.name() == Some("VRAM")),
            "focus must land on VRAM"
        );
        w.frame(&mut app, (1200.0, 1000.0), vec![space()]);
        let after = w.frame(&mut app, (1200.0, 1000.0), vec![]);
        assert_eq!(
            proc_sort_preset(&module_of(&app.cfg, store::ModuleKind::ProcessTable)),
            (SortKey::GpuVram, true),
            "VRAM must default to high-first"
        );
        assert!(
            after.texts.iter().any(|t| t == "VRAM▼"),
            "the glyph must follow VRAM: {:?}",
            after.texts
        );
        assert_eq!(
            row_order(&after),
            ["gpu-row-3", "gpu-row-1", "gpu-row-2"],
            "VRAM desc: highest first, absent last"
        );
        // Second activation on the active VRAM header reverses, absent last.
        let (_, f) = w
            .focus_matching(&mut app, (1200.0, 1000.0), 60, |n| {
                n.name() == Some("VRAM▼") && n.click
            })
            .expect("the active VRAM header must stay Tab-reachable");
        assert!(
            f.focus().is_some_and(|n| n.name() == Some("VRAM▼")),
            "focus must land on VRAM▼"
        );
        w.frame(&mut app, (1200.0, 1000.0), vec![space()]);
        let after = w.frame(&mut app, (1200.0, 1000.0), vec![]);
        assert_eq!(
            proc_sort_preset(&module_of(&app.cfg, store::ModuleKind::ProcessTable)),
            (SortKey::GpuVram, false),
            "a second activation must reverse VRAM"
        );
        assert_eq!(
            row_order(&after),
            ["gpu-row-1", "gpu-row-3", "gpu-row-2"],
            "VRAM asc: lowest first, absent still last"
        );
    }

    /// Issue #143: at 960 and 1366 px wide the new columns do not clip the
    /// workload column that follows them, and the row names stay readable.
    #[test]
    fn gpu_columns_do_not_clip_at_960_or_1366() {
        use crate::app::tests::a11y::Walk;
        for (w_px, h) in [(960.0, 1000.0), (1366.0, 768.0)] {
            let mut app = App::with(Config::default(), Some("t".into()), TokenSource::Env, None);
            app.onboard = None;
            let now = client::now_ms();
            fake_state(&app, now);
            let mut walk = Walk::new();
            let f = walk.settle(&mut app, (w_px, h));
            assert_eq!(
                gpu_header_names(&f, Locale::English).len(),
                2,
                "{w_px}x{h}: GPU headers must show: {:?}",
                f.tree_text()
            );
            assert!(
                f.texts.iter().any(|t| t == "62.3%"),
                "{w_px}x{h}: hottest row GPU% must be visible: {:?}",
                f.texts
            );
            assert!(
                f.visible_texts()
                    .iter()
                    .all(|(r, _)| r.right() <= w_px + 1.0),
                "{w_px}x{h}: a visible text run sticks out of the window"
            );
            // The GPU header itself must be in the visible set, not only in
            // the painted texts (a column painted under the clip is hidden).
            assert!(
                f.visible_texts()
                    .iter()
                    .any(|(_, txt)| txt == "GPU%" || txt == "VRAM"),
                "{w_px}x{h}: GPU headers must be visible, not clipped"
            );
        }
    }

    /// Both IO columns of both tables, from the AccessKit tree the client
    /// actually built: the roll-up pair and the process-table pair.
    fn io_header_names(f: &crate::app::tests::a11y::Frame, loc: Locale) -> Vec<String> {
        use crate::l10n;
        let read = l10n::text(loc, Key::ColIoRead);
        let write = l10n::text(loc, Key::ColIoWrite);
        f.nodes
            .iter()
            .filter_map(|n| n.name())
            .filter(|n| n.starts_with(read) || n.starts_with(write))
            .map(str::to_string)
            .collect()
    }

    /// Issue #106 (U3-02): a pre-I/O agent gets no IO column at all, in either
    /// table, in every locale. The fields do not exist on its wire (0.5.0
    /// added them), so a column would be a permanent em dash; the width-only
    /// columns that did exist on 0.4.x (MEM, workload) must survive, which is
    /// what makes this "degrade to no column" rather than "narrow layout".
    #[test]
    fn a_pre_io_agent_gets_no_io_columns_in_the_wide_layout() {
        use crate::app::tests::a11y::Walk;
        use crate::l10n;
        for loc in Locale::ALL {
            let mut app = App::with(
                Config {
                    language: loc.id().to_string(),
                    ..Config::default()
                },
                Some("t".into()),
                TokenSource::Env,
                None,
            );
            app.onboard = None;
            let now = client::now_ms();
            sortable_workloads(&app, now);
            agent_version_state(&app, now, Some("0.4.4"));
            let mut w = Walk::new();
            let f = w.settle(&mut app, (1200.0, 1000.0));
            assert!(
                io_header_names(&f, loc).is_empty(),
                "{loc}: a 0.4.4 agent must get no IO column: {:?}",
                f.tree_text()
            );
            let read = l10n::text(loc, Key::ColIoRead);
            let write = l10n::text(loc, Key::ColIoWrite);
            assert!(
                !f.texts
                    .iter()
                    .any(|t| t.starts_with(read) || t.starts_with(write)),
                "{loc}: no IO header may be painted for a 0.4.4 agent: {:?}",
                f.texts
            );
            // Still the wide layout: the rest of the row is untouched.
            let mem = l10n::text(loc, Key::ColMem);
            let wk = l10n::text(loc, Key::ColWorkload);
            assert!(
                f.texts.iter().any(|t| t.starts_with(mem)),
                "{loc}: the MEM column must survive: {:?}",
                f.texts
            );
            assert!(
                f.texts.iter().any(|t| t.starts_with(wk)),
                "{loc}: the workload column must survive: {:?}",
                f.texts
            );
        }
    }

    /// Issue #106 (U3-02), the unknown mode, stated and pinned: an absent
    /// version, and a version this build cannot parse, are *unknown*, never
    /// "older". Both keep the columns. That is the honest direction — a
    /// current agent whose version string is unreadable must not lose a
    /// populated column, and a pre-IO agent's rows decode to `None` anyway, so
    /// the unknown case renders the columns with the unavailable em dash.
    #[test]
    fn an_unreadable_agent_version_keeps_the_io_columns() {
        use crate::app::tests::a11y::Walk;
        for version in [None, Some("dev"), Some("0.5")] {
            let mut app = App::with(Config::default(), Some("t".into()), TokenSource::Env, None);
            app.onboard = None;
            let now = client::now_ms();
            sortable_workloads(&app, now);
            agent_version_state(&app, now, version);
            let mut w = Walk::new();
            let f = w.settle(&mut app, (1200.0, 1000.0));
            assert_eq!(
                io_header_names(&f, Locale::English).len(),
                4,
                "{version:?}: an unreadable version is unknown, not old: {:?}",
                f.tree_text()
            );
            // Every fixture rate is None, so the columns render unavailable.
            assert!(
                f.texts.iter().any(|t| t == "\u{2014}"),
                "{version:?}: the em dash carries the absence: {:?}",
                f.texts
            );
        }
    }

    /// Issue #106 (b): a current agent keeps both IO columns, and the two
    /// absence modes stay distinct on screen. A readable counter that did not
    /// move paints `0 B/s` and no em dash anywhere; an unavailable counter
    /// paints the em dash and no `0 B/s` anywhere. Neither string may stand in
    /// for the other in either direction.
    #[test]
    fn current_agent_paints_zero_and_unavailable_io_rates_differently() {
        use crate::app::tests::a11y::Walk;
        fn paint(rate: Option<u64>) -> Vec<String> {
            let mut app = App::with(Config::default(), Some("t".into()), TokenSource::Env, None);
            app.onboard = None;
            let now = client::now_ms();
            let rows = (0..4u32)
                .map(|i| Process {
                    pid: 5000 + i,
                    name: format!("p-{}", 5000 + i),
                    cpu_usage: 0.0,
                    mem_bytes: 1 << 20,
                    user: "svc-user".into(),
                    state: "Sleeping".into(),
                    start_time_ms: 1_700_000_000_000 + 5000 + i as u64,
                    cgroup: String::new(),
                    io_read_bps: rate,
                    io_write_bps: rate,
                    gpu: Vec::new(),
                })
                .collect::<Vec<_>>();
            {
                let shared = app.shared();
                let mut s = shared.lock().unwrap();
                s.apply(Event::Connected, now);
                s.apply(
                    Event::Processes {
                        p: Processes {
                            process_count: rows.len() as u64,
                            rows,
                            sampled_at_ms: now,
                        },
                        recv_ms: now,
                    },
                    now,
                );
            }
            agent_version_state(&app, now, Some("0.5.0"));
            let mut w = Walk::new();
            w.settle(&mut app, (1200.0, 1000.0)).texts
        }
        let zero = paint(Some(0));
        assert!(
            zero.iter().any(|t| t == "0 B/s"),
            "a readable counter that did not move is a real zero: {zero:?}"
        );
        assert!(
            !zero.iter().any(|t| t == "\u{2014}"),
            "no IO cell may render unavailable when every counter was readable: {zero:?}"
        );
        let absent = paint(None);
        assert!(
            absent.iter().any(|t| t == "\u{2014}"),
            "an unavailable rate is an em dash: {absent:?}"
        );
        assert!(
            !absent.iter().any(|t| t == "0 B/s"),
            "unavailable must never render as zero: {absent:?}"
        );
    }

    /// Issue #106 (a)/(b) on a *served* connection: the wide layout is built
    /// from the state a real session filled over a real WebSocket, not from a
    /// fixture. Ignored by default because it needs a scratch agent; point it
    /// at one agent and state which wire that agent serves:
    ///
    /// ```text
    /// EBBTOP_U3_LIVE_WS=ws://127.0.0.1:45990/ws \
    /// EBBTOP_U3_LIVE_TOKEN=$(cat <state>/token) \
    /// EBBTOP_U3_LIVE_EXPECT=io \
    /// cargo test -p ebbtop-gui --lib live_wide_layout_follows_the_served_agent \
    ///   -- --ignored --nocapture
    /// ```
    ///
    /// Four modes, because row visibility is part of each claim (the table
    /// sorts CPU-high, so `EBBTOP_U3_LIVE_FILTER` — a pid, a name or a user —
    /// puts the row the claim is about on screen):
    ///
    /// - `io` = an agent that serves fields 9/10: both IO columns in both
    ///   tables, at least one served rate in the state, session connected.
    /// - `io-zero` = the same agent filtered to a readable idle pid: that row
    ///   is a real `0 B/s`, not an em dash.
    /// - `io-dash` = the same agent filtered to a pid whose counter it cannot
    ///   read (pid 1 for a non-root agent): that row is an em dash, and no
    ///   cell claims a zero for it.
    /// - `no-io` = an agent that predates the fields (e.g. v0.4.4): no IO
    ///   column at all, and the session still healthy — rows and a
    ///   version-bearing metrics frame, no disconnect.
    #[test]
    #[ignore = "needs a served scratch agent: EBBTOP_U3_LIVE_WS, EBBTOP_U3_LIVE_TOKEN, EBBTOP_U3_LIVE_EXPECT=io|no-io"]
    fn live_wide_layout_follows_the_served_agent() {
        use crate::app::tests::a11y::Walk;
        let url = std::env::var("EBBTOP_U3_LIVE_WS")
            .expect("set EBBTOP_U3_LIVE_WS to a served agent, e.g. ws://127.0.0.1:45990/ws");
        let token = std::env::var("EBBTOP_U3_LIVE_TOKEN")
            .ok()
            .filter(|t| !t.trim().is_empty());
        let expect = std::env::var("EBBTOP_U3_LIVE_EXPECT").unwrap_or_default();
        assert!(
            matches!(expect.as_str(), "io" | "io-zero" | "io-dash" | "no-io"),
            "EBBTOP_U3_LIVE_EXPECT must be io, io-zero, io-dash or no-io, got {expect:?}"
        );
        let filter = std::env::var("EBBTOP_U3_LIVE_FILTER").unwrap_or_default();
        if expect != "io" && expect != "no-io" {
            assert!(
                !filter.is_empty(),
                "EBBTOP_U3_LIVE_EXPECT={expect} needs EBBTOP_U3_LIVE_FILTER (the pid the claim is about)"
            );
        }
        let cfg = Config {
            sources: vec![store::Source {
                name: "live".into(),
                url: url.clone(),
                ..Default::default()
            }],
            ..Default::default()
        };
        let mut app = App::with(cfg, token, TokenSource::Env, None);
        // Row visibility is part of the claim: the table sorts CPU-high, so a
        // named idle row is only on screen when the filter selects it.
        set_process_filter(&mut app.cfg, &filter.clone());
        let ctx = egui::Context::default();
        style(&ctx);
        app.start_client(&ctx);
        // Wait for a served frame: rows, a host name and the agent's own
        // version. A pre-IO agent still reports its version (0.2.8 added the
        // field), so `version.is_some()` is true for v0.4.4 too. The two `io`
        // modes also wait for the first pass that carries rates: the agent's
        // first due pass only primes its per-pid baseline, so a frame served
        // in the first seconds honestly has none, and the claim here is about
        // what a populated rate renders as. A pre-IO agent never sends one,
        // which is the point of `no-io`.
        let want_rates = expect != "no-io";
        // `io-zero` additionally waits for its own filtered row to carry a
        // rate: a row that is still priming would render an em dash.
        let want_filtered_rate = expect == "io-zero";
        let deadline = std::time::Instant::now() + Duration::from_secs(45);
        loop {
            {
                let shared = app.shared();
                let s = shared.lock().unwrap();
                let rows = s.procs.as_ref().map_or(0, |p| p.rows.len());
                let rated = s.procs.as_ref().map_or(0, |p| {
                    p.rows.iter().filter(|r| r.io_read_bps.is_some()).count()
                });
                let filtered_rated = !want_filtered_rate
                    || s.procs.as_ref().is_some_and(|p| {
                        p.rows
                            .iter()
                            .any(|r| format!("{}", r.pid) == filter && r.io_read_bps.is_some())
                    });
                let ready = rows > 0
                    && (!want_rates || (rated > 0 && filtered_rated))
                    && s.metrics
                        .as_ref()
                        .is_some_and(|m| !m.hostname.is_empty() && m.agent_version.is_some());
                if ready {
                    break;
                }
            }
            assert!(
                std::time::Instant::now() < deadline,
                "no served frame with the expected shape from {url} within 45s"
            );
            std::thread::sleep(Duration::from_millis(100));
        }
        let (rows, version, host, conn, rated, filtered_row) = {
            let shared = app.shared();
            let s = shared.lock().unwrap();
            let rows = s.procs.as_ref().map_or(0, |p| p.rows.len());
            let rated = s.procs.as_ref().map_or(0, |p| {
                p.rows.iter().filter(|r| r.io_read_bps.is_some()).count()
            });
            let filtered_row = s.procs.as_ref().and_then(|p| {
                p.rows
                    .iter()
                    .find(|r| !filter.is_empty() && format!("{}", r.pid) == filter)
                    .map(|r| (r.pid, r.name.clone(), r.io_read_bps, r.io_write_bps))
            });
            (
                rows,
                s.metrics
                    .as_ref()
                    .and_then(|m| m.agent_version.clone())
                    .unwrap_or_default(),
                s.metrics
                    .as_ref()
                    .map(|m| m.hostname.clone())
                    .unwrap_or_default(),
                s.conn.clone(),
                rated,
                filtered_row,
            )
        };
        let mut w = Walk::new();
        let f = w.settle(&mut app, (1200.0, 1000.0));
        let headers = io_header_names(&f, Locale::English);
        let dashes = f.texts.iter().filter(|t| *t == "\u{2014}").count();
        let zeros = f.texts.iter().filter(|t| *t == "0 B/s").count();
        println!(
            "live: url={url} host={host} agent_version={version} rows={rows} \
             rated_rows={rated} filtered_row={filtered_row:?} conn={conn:?} \
             io_headers={} em_dash_cells={dashes} zero_rate_cells={zeros}",
            headers.len()
        );
        assert!(
            matches!(conn, ebbtop_core::history::Conn::Connected),
            "the served session must stay connected: {conn:?}"
        );
        assert!(rows > 0, "the served session reported no process rows");
        if expect != "no-io" {
            assert_eq!(
                headers.len(),
                4,
                "a current agent keeps both IO columns in both tables: {:?}",
                f.tree_text()
            );
        }
        if expect == "io" {
            assert!(
                rated > 0,
                "the served state must carry per-process rates for this mode"
            );
        } else if expect == "io-dash" {
            assert!(
                dashes > 0,
                "a counter the agent could not read must render an em dash: {:?}",
                f.texts
            );
            assert_eq!(
                filtered_row.as_ref().map(|r| r.2),
                Some(None),
                "the filtered row must be the unreadable one: {filtered_row:?}"
            );
        } else if expect == "io-zero" {
            assert!(
                zeros > 0,
                "a readable counter that did not move must render 0 B/s: {:?}",
                f.texts
            );
            assert!(
                !f.texts.iter().any(|t| t == "\u{2014}"),
                "the filtered rows all had readable counters, so no em dash: {:?}",
                f.texts
            );
        } else {
            assert!(
                headers.is_empty(),
                "a pre-IO agent must get no IO column: {:?}",
                f.tree_text()
            );
            assert_eq!(dashes, 0, "no IO column means no IO em dash cell");
            assert_eq!(zeros, 0, "no IO column means no IO rate cell");
        }
    }

    // ---- Linked tables: group scroll, independent inner scrolls, hover ----

    fn text_rects(shapes: &[egui::epaint::ClippedShape]) -> Vec<(String, egui::Rect)> {
        fn walk(s: &egui::Shape, out: &mut Vec<(String, egui::Rect)>) {
            match s {
                egui::Shape::Text(t) => {
                    out.push((t.galley.text().to_string(), t.visual_bounding_rect()))
                }
                egui::Shape::Vec(v) => v.iter().for_each(|x| walk(x, out)),
                _ => {}
            }
        }
        let mut out = vec![];
        shapes.iter().for_each(|c| walk(&c.shape, &mut out));
        out
    }

    fn fill_rects(shapes: &[egui::epaint::ClippedShape]) -> Vec<(egui::Rect, egui::Color32)> {
        fn walk(s: &egui::Shape, out: &mut Vec<(egui::Rect, egui::Color32)>) {
            match s {
                egui::Shape::Rect(r) => out.push((r.rect, r.fill)),
                egui::Shape::Vec(v) => v.iter().for_each(|x| walk(x, out)),
                _ => {}
            }
        }
        let mut out = vec![];
        shapes.iter().for_each(|c| walk(&c.shape, &mut out));
        out
    }

    /// One frame on a caller-owned context, so scroll offsets and hover state
    /// accumulate across frames (unlike `render`, which resets the context).
    fn frame(
        ctx: &egui::Context,
        app: &mut App,
        w: f32,
        h: f32,
        events: Vec<egui::Event>,
    ) -> Vec<egui::epaint::ClippedShape> {
        {
            let shared = app.shared();
            let mut s = shared.lock().unwrap();
            if s.last_new_sample_recv_ms != 0 {
                s.last_new_sample_recv_ms = client::now_ms();
            }
        }
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(w, h),
            )),
            focused: true,
            events,
            ..Default::default()
        };
        let mut out = ctx.run_ui(input, |ui| app.draw(ui));
        out.textures_delta.clear();
        out.shapes
    }

    fn wheel(dy: f32) -> egui::Event {
        egui::Event::MouseWheel {
            unit: egui::MouseWheelUnit::Point,
            delta: egui::vec2(0.0, dy),
            phase: egui::TouchPhase::Move,
            source: egui::MouseWheelSource::Wheel,
            modifiers: egui::Modifiers::default(),
        }
    }

    /// 30 workloads x 8 processes: both tables overflow their caps, so both
    /// inner scroll areas have a non-zero range to scroll independently.
    fn many_workloads(app: &App, now: u64) {
        let mut rows = vec![];
        let mut pid = 1000u32;
        for w in 0..30u32 {
            let cg = format!(
                "/user.slice/user-1000.slice/user@1000.service/app.slice/wl-{w:02}.service"
            );
            for k in 0..8u32 {
                rows.push(Process {
                    pid,
                    name: format!("p{w:02}-{k}"),
                    cpu_usage: k as f32,
                    mem_bytes: (w as u64 + 1) * (10 << 20),
                    user: "svc-user".into(),
                    state: "Sleeping".into(),
                    start_time_ms: pid as u64,
                    cgroup: cg.clone(),
                    io_read_bps: None,
                    io_write_bps: None,
                    gpu: Vec::new(),
                });
                pid += 1;
            }
        }
        let shared = app.shared();
        let mut s = shared.lock().unwrap();
        s.apply(Event::Connected, now);
        s.apply(
            Event::Processes {
                p: Processes {
                    process_count: rows.len() as u64,
                    rows,
                    sampled_at_ms: now,
                },
                recv_ms: now,
            },
            now,
        );
    }

    #[test]
    fn tables_group_scrolls_when_panes_overflow() {
        let mut app = App::with(Config::default(), None, TokenSource::Missing, None);
        // Keep only the process-zone modules so the group gets a predictable
        // viewport (the one list is the only source of visibility now).
        let process_only: Vec<store::ModuleEntry> = app
            .cfg
            .module_list()
            .into_iter()
            .filter(|m| m.kind.zone() == store::ModuleZone::Process)
            .collect();
        app.cfg.set_module_list(process_only);
        let now = client::now_ms();
        many_workloads(&app, now);
        let ctx = egui::Context::default();
        style(&ctx);
        // Short window: workloads still shows (>=240px) but workloads+proc
        // overflow, so the GROUP scrolls instead of squeezing the proc table.
        // A couple of frames let the proc-chrome calibration settle.
        let mut s = vec![];
        for _ in 0..3 {
            s = frame(&ctx, &mut app, 1600.0, 350.0, vec![]);
        }
        let t = texts(&s);
        assert!(
            t.iter().any(|x| x.contains("workloads")),
            "workloads pane should show: {t:?}"
        );
        assert!(
            t.iter().any(|x| x.contains("proc")),
            "proc pane should show: {t:?}"
        );
        assert!(
            app.group_scroll_max > 0.0,
            "group should scroll when panes overflow"
        );
        // Tall window: everything fits, no group scroll (looks like before).
        for _ in 0..3 {
            frame(&ctx, &mut app, 1600.0, 1200.0, vec![]);
        }
        assert_eq!(
            app.group_scroll_max, 0.0,
            "group should not scroll when content fits"
        );
    }

    #[test]
    fn table_inner_scrolls_are_independent() {
        let mut app = App::with(Config::default(), None, TokenSource::Missing, None);
        let now = client::now_ms();
        many_workloads(&app, now);
        let ctx = egui::Context::default();
        style(&ctx);
        let (w, h) = (1600.0, 1000.0);
        let s1 = frame(&ctx, &mut app, w, h, vec![]);
        let tr1 = text_rects(&s1);
        // Topmost "wl-29" is the workloads pane's first row (biggest memory);
        // the same label also appears lower down in the proc Workload column.
        let wl_y = tr1
            .iter()
            .filter(|(s, _)| s == "wl-29")
            .map(|(_, r)| r.center().y)
            .min_by(|a, b| a.partial_cmp(b).unwrap())
            .expect("wl-29 workload row visible");
        let proc_pos = tr1
            .iter()
            .find(|(s, _)| s == "p00-7")
            .map(|(_, r)| r.center())
            .expect("a proc row visible");
        let proc_y_before = tr1
            .iter()
            .find(|(s, _)| s == "p00-7")
            .map(|(_, r)| r.center().y)
            .unwrap();
        // Wheel down over the proc table only.
        for _ in 0..3 {
            frame(
                &ctx,
                &mut app,
                w,
                h,
                vec![egui::Event::PointerMoved(proc_pos), wheel(-400.0)],
            );
        }
        let s2 = frame(
            &ctx,
            &mut app,
            w,
            h,
            vec![egui::Event::PointerMoved(proc_pos)],
        );
        let tr2 = text_rects(&s2);
        // The proc body scrolled: the aimed row moved up or off the top.
        let proc_y_after = tr2
            .iter()
            .find(|(s, _)| s == "p00-7")
            .map(|(_, r)| r.center().y);
        assert!(
            proc_y_after.is_none_or(|y| y < proc_y_before - 1.0),
            "proc table should have scrolled under the wheel"
        );
        // The workloads body did NOT follow: its first row stays put.
        let wl_y_after = tr2
            .iter()
            .filter(|(s, _)| s == "wl-29")
            .map(|(_, r)| r.center().y)
            .min_by(|a, b| a.partial_cmp(b).unwrap())
            .expect("wl-29 still visible");
        assert!(
            (wl_y_after - wl_y).abs() < 0.5,
            "workloads must not follow the proc scroll: {wl_y:.1} -> {wl_y_after:.1}"
        );
    }

    /// Fill egui paints for a hovered table row under `Visuals::dark()`
    /// (`visuals.widgets.hovered.bg_fill`). Nothing else in these panes uses it.
    fn row_hover_fill() -> egui::Color32 {
        egui::Color32::from_gray(70)
    }

    /// True when a row-hover fill covers the label's centre: that row is being
    /// painted as hovered.
    fn row_highlighted(shapes: &[egui::epaint::ClippedShape], label: &egui::Rect) -> bool {
        let c = label.center();
        fill_rects(shapes)
            .iter()
            .any(|(fr, fill)| *fill == row_hover_fill() && fr.contains(c))
    }

    /// Y centre of the topmost rendered label with exactly this text. Both
    /// tables put their leading column at x ≈ 17, so the table header and the
    /// data rows under it share a column and are told apart only by y.
    fn header_y(shapes: &[egui::epaint::ClippedShape], header: &str) -> f32 {
        text_rects(shapes)
            .into_iter()
            .filter(|(s, r)| s == header && r.left() < 60.0)
            .map(|(_, r)| r.center().y)
            .min_by(|a, b| a.partial_cmp(b).unwrap())
            .unwrap_or_else(|| panic!("no {header:?} header label in the leading column"))
    }

    /// The rows of one table, from the labels in its leading column: process
    /// rows open with a numeric pid, workload rows with the workload name. The
    /// header above them is skipped by y, so no implementation symbol is
    /// involved — only rendered text rects.
    fn table_rows(shapes: &[egui::epaint::ClippedShape], pids: bool) -> Vec<(String, egui::Rect)> {
        let header = if pids { "PID" } else { "Workload" };
        let cutoff = header_y(shapes, header) + 4.0;
        text_rects(shapes)
            .into_iter()
            .filter(|(s, r)| r.left() < 60.0 && !s.is_empty() && r.center().y > cutoff)
            .filter(|(s, _)| s.chars().all(|c| c.is_ascii_digit()) == pids)
            .collect()
    }

    /// A point inside a row's band that is clear of its own label text: a label
    /// under the pointer makes that cell non-hovered, so the row response would
    /// report no hover at all.
    fn row_aim(row: &egui::Rect) -> egui::Pos2 {
        egui::pos2(400.0, row.center().y)
    }

    /// Aim at a row for a few frames: egui's own row hover is captured for the
    /// next frame, so a single frame would race it.
    fn aim_at(
        ctx: &egui::Context,
        app: &mut App,
        w: f32,
        h: f32,
        target: egui::Pos2,
    ) -> Vec<egui::epaint::ClippedShape> {
        let mut shapes = frame(ctx, app, w, h, vec![]);
        for _ in 0..4 {
            shapes = frame(ctx, app, w, h, vec![egui::Event::PointerMoved(target)]);
        }
        shapes
    }

    /// The row labelled `label` in one table's leading column.
    fn row_labelled(shapes: &[egui::epaint::ClippedShape], label: &str, pids: bool) -> egui::Rect {
        table_rows(shapes, pids)
            .into_iter()
            .find(|(s, _)| s == label)
            .map(|(_, r)| r)
            .unwrap_or_else(|| {
                panic!(
                    "no row labelled {label:?} in the {} table",
                    if pids { "proc" } else { "workloads" }
                )
            })
    }

    /// The single row the pointer is aimed at (its leading-column label rect).
    fn aim_row(
        ctx: &egui::Context,
        app: &mut App,
        w: f32,
        h: f32,
        label: &str,
        pids: bool,
    ) -> (Vec<egui::epaint::ClippedShape>, egui::Rect) {
        let idle = frame(ctx, app, w, h, vec![]);
        let row = row_labelled(&idle, label, pids);
        let shapes = aim_at(ctx, app, w, h, row_aim(&row));
        (shapes, row)
    }

    /// Hovering a workload row must not light any process row, and hovering a
    /// process row must not light any workload row — not even, in the second
    /// case, the row of the workload that row belongs to.
    #[test]
    fn hover_does_not_mirror_between_tables() {
        let mut app = App::with(Config::default(), None, TokenSource::Missing, None);
        let now = client::now_ms();
        workload_rows(&app, now);
        let ctx = egui::Context::default();
        style(&ctx);
        let (w, h) = (1600.0, 1000.0);

        // Workload -> proc: atlas-db owns pid 2730, 2862 and 2727, so a mirror
        // would light exactly those.
        let (shapes, row) = aim_row(&ctx, &mut app, w, h, "atlas-db", false);
        assert!(
            row_highlighted(&shapes, &row),
            "the hovered workload row must still show its own hover highlight"
        );
        for (label, rect) in table_rows(&shapes, true) {
            assert!(
                !row_highlighted(&shapes, &rect),
                "hovering workload atlas-db lit proc row pid {label}: {rect:?}"
            );
        }

        // Proc -> workload: hovering pid 2730 (a atlas-db process) must not light
        // the atlas-db roll-up row or any other workload row.
        let (shapes, row) = aim_row(&ctx, &mut app, w, h, "2730", true);
        assert!(
            row_highlighted(&shapes, &row),
            "the hovered proc row must still show its own hover highlight"
        );
        for (label, rect) in table_rows(&shapes, false) {
            assert!(
                !row_highlighted(&shapes, &rect),
                "hovering proc row 2730 lit workload row {label:?}: {rect:?}"
            );
        }
    }

    /// Within-table hover survives as the table's own feedback: hovering one row
    /// highlights that row and no neighbouring row, and the other table shows no
    /// hover highlight at all in the same frame.
    #[test]
    fn within_table_hover_highlights_only_hovered_row() {
        let mut app = App::with(Config::default(), None, TokenSource::Missing, None);
        let now = client::now_ms();
        workload_rows(&app, now);
        let ctx = egui::Context::default();
        style(&ctx);
        let (w, h) = (1600.0, 1000.0);

        // Proc table: exactly the aimed-at pid row is highlighted.
        let (shapes, _) = aim_row(&ctx, &mut app, w, h, "2730", true);
        let rows = table_rows(&shapes, true);
        assert!(
            rows.len() > 2,
            "proc table should show several rows: {rows:?}"
        );
        let lit: Vec<&str> = rows
            .iter()
            .filter(|(_, r)| row_highlighted(&shapes, r))
            .map(|(s, _)| s.as_str())
            .collect();
        assert_eq!(
            lit,
            vec!["2730"],
            "only the hovered proc row may be highlighted: {lit:?}"
        );
        for (label, rect) in table_rows(&shapes, false) {
            assert!(
                !row_highlighted(&shapes, &rect),
                "workload row {label:?} highlighted while hovering a proc row: {rect:?}"
            );
        }

        // Workload table: exactly the aimed-at workload row is highlighted.
        let (shapes, _) = aim_row(&ctx, &mut app, w, h, "atlas-db", false);
        let rows = table_rows(&shapes, false);
        assert!(
            rows.len() > 2,
            "workloads table should show several rows: {rows:?}"
        );
        let lit: Vec<&str> = rows
            .iter()
            .filter(|(_, r)| row_highlighted(&shapes, r))
            .map(|(s, _)| s.as_str())
            .collect();
        assert_eq!(
            lit,
            vec!["atlas-db"],
            "only the hovered workload row may be highlighted: {lit:?}"
        );
        for (label, rect) in table_rows(&shapes, true) {
            assert!(
                !row_highlighted(&shapes, &rect),
                "proc row {label:?} highlighted while hovering a workload row: {rect:?}"
            );
        }
    }

    // ---- E4: pairing diagnostics and support summary ---------------------
    //
    // The wizard probe is driven through a pre-filled channel here (no
    // socket at all); the classifier's real fixtures live in ebbtop-core.

    /// Dummy secret. It must never reach a rendered frame, the log or the
    /// support summary.
    const SENTINEL: &str = "DUMMYSENTINEL0123456789abcdef0123456789abcdef0123456789abcdef0123";

    fn wizard_app() -> App {
        App::with(Config::default(), None, TokenSource::Missing, None)
    }

    fn fill_wizard(app: &mut App, name: &str, url: &str, token: &str) {
        let ob = app.onboard.as_mut().expect("wizard open");
        ob.name = name.into();
        ob.url = url.into();
        ob.token = token.into();
    }

    /// Simulate the runtime task answering the in-flight Test with `r`. The
    /// app polls it on the next frame, exactly as it polls a real probe.
    fn deliver_probe(app: &mut App, r: Result<String, String>) {
        let (tx, rx) = std::sync::mpsc::channel();
        tx.send(r).expect("queue the probe result");
        let current = app.onboard_current();
        let ob = app.onboard.as_mut().expect("wizard open");
        ob.rx = Some(rx);
        ob.testing = true;
        start_onboard_probe(ob, &current.name, &current.url, &current.token);
    }

    /// The wizard's probe channel, kept open so a completion can be made to
    /// land after the user has edited the fields.
    fn start_stale_probe(app: &mut App) -> std::sync::mpsc::Sender<Result<String, String>> {
        let current = app.onboard_current();
        let (tx, rx) = std::sync::mpsc::channel();
        let ob = app.onboard.as_mut().expect("wizard open");
        ob.rx = Some(rx);
        ob.testing = true;
        start_onboard_probe(ob, &current.name, &current.url, &current.token);
        tx
    }

    /// Force a completion onto the wizard's poll with no Test behind it: the
    /// channel is attached without a `start`, so the poll's `pending` guard is
    /// the only thing standing between it and the frame. This is the second
    /// layer of the abandoned-Test rule (a result that lands after `reset`).
    fn deliver_unsolicited(
        app: &mut App,
        r: Result<String, String>,
    ) -> std::sync::mpsc::Sender<Result<String, String>> {
        let (tx, rx) = std::sync::mpsc::channel();
        tx.send(r).expect("queue the unsolicited result");
        let ob = app.onboard.as_mut().expect("wizard open");
        ob.rx = Some(rx);
        ob.testing = true;
        tx
    }

    fn joined(t: &[String]) -> String {
        t.join("\n")
    }

    // ---- Connection-time network guidance (issue 60) --------------------
    //
    // The note has to be on every surface that takes a credential, above both
    // entry routes, and it has to survive the compact window: the wizard is
    // not resizable, so two extra wrapped lines must not push an action past
    // the edge at 480x420.

    fn net_transport() -> &'static str {
        crate::l10n::text(Locale::English, Key::NetNoteTransport)
    }

    /// The wizard draws the note before either route, and the URL field picks
    /// its second line: plain on the shipped default, the unsupported-monitoring
    /// line once the address says wss://. No credential is entered for this, so
    /// the note is present on the very first frame — before a reader has chosen
    /// a route at all.
    #[test]
    fn wizard_shows_network_guidance_before_either_route() {
        let mut app = wizard_app();
        let t = joined(&render(&mut app, 960.0, 1000.0));
        assert!(t.contains(net_transport()), "transport line missing:\n{t}");
        assert!(
            t.contains(crate::l10n::text(Locale::English, Key::NetNotePrivate)),
            "the empty address must take the plain ws:// line:\n{t}"
        );
        // Both routes are offered on the same frame as the note.
        for s in ["Find agents on this network", "Test", "Use a pairing code"] {
            assert!(t.contains(s), "route {s:?} missing:\n{t}");
        }

        fill_wizard(&mut app, "h", "wss://h:45976/ws", SENTINEL);
        let t = joined(&render(&mut app, 960.0, 1000.0));
        assert!(
            t.contains(crate::l10n::text(Locale::English, Key::NetNoteWss)),
            "a wss:// address must take the unsupported-monitoring line:\n{t}"
        );
        assert!(
            !t.contains(crate::l10n::text(Locale::English, Key::NetNotePrivate)),
            "the shared-LAN warning is wrong on a wss:// address:\n{t}"
        );
    }

    /// Settings carries it on both credential surfaces: the manual add row
    /// (followed by the pairing block, which has its own copy) and the
    /// Connection tab, which can overwrite the active source's token. Each is
    /// driven by its own field, not by the other pane's text.
    #[test]
    fn settings_shows_network_guidance_on_both_credential_surfaces() {
        let mut app = App::with(two_source_cfg(), Some("t".into()), TokenSource::Env, None);
        app.onboard = None;
        app.settings_open = true;

        app.settings_tab = SettingsTab::Sources;
        app.source_url_edit = "ws://10.0.0.5:45976/ws".into();
        app.pair_addr_edit.clear();
        let t = joined(&render(&mut app, 960.0, 1000.0));
        assert!(
            t.matches(net_transport()).count() >= 2,
            "the Sources tab must carry the note for the manual row AND the pair block:\n{t}"
        );
        // The add row's field drives one, the pair field the other: point the
        // pair address at wss:// and the manual row at plain ws:// and both
        // lines must appear at once.
        app.pair_addr_edit = "wss://h:45976/ws".into();
        let t = joined(&render(&mut app, 960.0, 1000.0));
        assert!(
            t.contains(crate::l10n::text(Locale::English, Key::NetNoteWss)),
            "the pair block's wss:// address did not reach its own note:\n{t}"
        );
        assert!(
            t.contains(crate::l10n::text(Locale::English, Key::NetNotePrivate)),
            "the manual row's plain address lost its own note:\n{t}"
        );

        app.settings_tab = SettingsTab::Connection;
        app.url_edit = "ws://10.0.0.7:45976/ws".into();
        let t = joined(&render(&mut app, 960.0, 1000.0));
        assert!(
            t.contains(net_transport()),
            "Connection tab has no note:\n{t}"
        );
        assert!(
            t.contains(crate::l10n::text(Locale::English, Key::NetNotePrivate)),
            "the Connection tab's address did not reach the note:\n{t}"
        );
        app.url_edit = "wss://h:45976/ws".into();
        let t = joined(&render(&mut app, 960.0, 1000.0));
        assert!(
            t.contains(crate::l10n::text(Locale::English, Key::NetNoteWss)),
            "the Connection tab must follow its address too:\n{t}"
        );
    }

    /// Compact window: the wizard is a fixed 560 pt window and is not
    /// resizable, so the two guidance lines must wrap inside that width
    /// rather than widen the window or push a control off it — in both address
    /// states, because the `wss://` line is the longer one and a fix that only
    /// measures the plain line would miss it.
    ///
    /// At 480x420 the *whole* body is painted at a negative left offset on a
    /// settled frame — a 560 pt window centred on a 480 pt screen — and it
    /// already is on `main` (`Add your first host...` sits at x=-40 with no
    /// note present). So the bar here is not "nothing is ever off-screen at
    /// 480"; it is "the note adds nothing": it starts at the same origin as the
    /// intro line beside it and is no wider than the window's content width,
    /// and the action row is still painted. The two larger sizes are held to
    /// full containment.
    #[test]
    fn network_guidance_fits_the_compact_wizard() {
        // Painted galleys carry the soft-wrap newlines, so match on text with
        // the whitespace squeezed out rather than on the verbatim string.
        fn squash(s: &str) -> String {
            s.chars().filter(|c| !c.is_whitespace()).collect()
        }
        for url in ["ws://10.0.0.5:45976/ws", "wss://10.0.0.5:45976/ws"] {
            for (w, h) in [(960.0f32, 1000.0f32), (480.0, 420.0), (640.0, 480.0)] {
                let mut app = wizard_app();
                fill_wizard(&mut app, "h", url, SENTINEL);
                let ctx = egui::Context::default();
                style(&ctx);
                // Three frames on one context: the window's first frame is the
                // layout pass, and a single frame paints no body on a fresh
                // context (the same reason `render_age` settles).
                let mut shapes = vec![];
                for _ in 0..3 {
                    shapes = frame(&ctx, &mut app, w, h, vec![]);
                }
                let rects = text_rects(&shapes);
                let find = |needle: &str| {
                    let want = squash(needle);
                    let head: String = want.chars().take(32).collect();
                    rects
                        .iter()
                        .find(|(s, _)| squash(s).starts_with(&head))
                        .map(|(_, r)| *r)
                        .unwrap_or_else(|| panic!("{w}x{h} {url}: {needle:?} is not painted"))
                };
                // The note is drawn, both lines, at the wizard's own text origin.
                let transport = find(crate::l10n::text(Locale::English, Key::NetNoteTransport));
                let second = find(crate::l10n::text(
                    Locale::English,
                    crate::widgets::network_note_address_key(url),
                ));
                let intro = find("Add your first host.");
                // `Label::wrap` sizes the galley to the available width, so a
                // painted line's `width()` is the wrap width, not the ink. What
                // can be measured is the right edge: it must stay inside the
                // window's 560 pt content column (the body starts at the intro
                // line's x, which is negative at 480x420) and the note must
                // stay above the action row instead of pushing it.
                let content_right = intro.left() + 560.0;
                for r in [transport, second] {
                    assert!(
                        (r.left() - intro.left()).abs() < 1.0,
                        "{w}x{h} {url}: the note is not at the body's text origin: note {r:?} vs intro {intro:?}"
                    );
                    assert!(
                        r.right() <= content_right,
                        "{w}x{h} {url}: a note line ends at {:.0} pt, past the 560 pt body (right edge {content_right:.0})",
                        r.right()
                    );
                }
                assert!(
                    second.top() >= transport.top() && transport.bottom() <= second.top() + 1.0,
                    "{w}x{h} {url}: the two note lines are not stacked: {transport:?} {second:?}"
                );
                // The action row survives: the note did not displace it.
                let mut actions = 0;
                for action in ["Test", "Save and connect", "Use a pairing code", "Skip"] {
                    let r = find(action);
                    assert!(
                        r.bottom() > second.bottom(),
                        "{w}x{h} {url}: {action:?} sits at {r:?}, not below the note {second:?}"
                    );
                    assert!(
                        r.right() <= content_right + 1.0,
                        "{w}x{h} {url}: {action:?} is pushed past the 560 pt body: {r:?}"
                    );
                    actions += 1;
                }
                assert_eq!(actions, 4);
                if w >= 640.0 {
                    for (t, r) in rects {
                        // An empty galley (an empty text field's content)
                        // paints no glyphs, so it cannot overflow the
                        // screen; egui reports a NaN bounding rect for it
                        // in this manual-frame harness.
                        if t.is_empty() {
                            continue;
                        }
                        assert!(
                            r.left() >= -1.0 && r.right() <= w + 1.0,
                            "{w}x{h} {url}: text overflows the screen: {t:?} at {r:?}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn wizard_success_unlocks_save_for_the_exact_values() {
        let mut app = wizard_app();
        fill_wizard(&mut app, "h", "ws://127.0.0.1:1/ws", SENTINEL);
        deliver_probe(&mut app, Ok("fakehost".into()));
        let t = render(&mut app, 960.0, 1000.0);
        assert!(
            t.iter().any(|x| x.contains("connected: fakehost")),
            "no success line: {t:?}"
        );
        assert!(
            !t.iter()
                .any(|x| x.contains("Save unlocks after a green Test")),
            "green Test must drop the locked note: {t:?}"
        );
        // The gate itself (same function the Save button and Save use): a
        // green Test of exactly these values opens it.
        assert!(
            app.onboard_save_gate(),
            "green Test of the exact values must unlock Save"
        );
    }

    #[test]
    fn wizard_distinguishes_auth_refusal_from_an_unreachable_endpoint() {
        let mut auth = wizard_app();
        fill_wizard(&mut auth, "h", "ws://10.0.0.5/ws", SENTINEL);
        deliver_probe(
            &mut auth,
            Err("get_metrics: agent closed the connection before replying".into()),
        );
        let a = joined(&render(&mut auth, 960.0, 1000.0));

        let mut unreachable = wizard_app();
        fill_wizard(&mut unreachable, "h", "ws://10.0.0.5/ws", SENTINEL);
        deliver_probe(
            &mut unreachable,
            Err("get_metrics: IO error: Connection refused (os error 111)".into()),
        );
        let u = joined(&render(&mut unreachable, 960.0, 1000.0));

        assert!(
            a.contains("Closed right after the handshake"),
            "no auth headline:\n{a}"
        );
        assert!(
            a.contains("re-copy the token"),
            "auth refusal must name the token:\n{a}"
        );
        assert!(
            a.contains("older than 0.5.3"),
            "legacy-agent carrier case unnamed:\n{a}"
        );
        // F1: the wire cannot confirm a refusal, so the wizard must say the
        // class is an inference and name the non-agent close possibility
        // plus an endpoint-identity check.
        assert!(a.contains("infers"), "auth block claims confirmation:\n{a}");
        assert!(
            a.contains("another WebSocket service"),
            "non-agent case unnamed:\n{a}"
        );
        assert!(
            a.contains("host and port point at the EbbTop agent"),
            "no identity check:\n{a}"
        );
        assert!(
            !a.contains("private network"),
            "auth refusal got network advice:\n{a}"
        );
        assert!(
            !a.contains("No route to the agent"),
            "auth refusal mislabelled:\n{a}"
        );
        assert!(
            !a.contains("Nothing is reachable at that address"),
            "auth refusal got network advice:\n{a}"
        );

        assert!(
            u.contains("No route to the agent"),
            "no unreachable headline:\n{u}"
        );
        assert!(
            u.contains("private network or VPN"),
            "unreachable must name the network:\n{u}"
        );
        assert!(
            !u.contains("Closed right after the handshake"),
            "network failure mislabelled as close:\n{u}"
        );
        assert!(
            !u.contains("Re-copy the token"),
            "network failure got token advice:\n{u}"
        );

        // The scrubbed detail is shown, and the token never is.
        assert!(
            a.contains("detail: get_metrics: agent closed the connection"),
            "detail missing:\n{a}"
        );
        assert!(!a.contains(SENTINEL), "wizard leaked the token:\n{a}");
        // Save stays locked after a failed Test.
        assert!(
            !auth.onboard_save_gate(),
            "a failed Test must not unlock Save"
        );
        assert!(
            !unreachable.onboard_save_gate(),
            "a failed Test must not unlock Save"
        );
    }

    #[test]
    fn wizard_timeout_and_ambiguous_failures_name_the_checks_to_make() {
        for (err, headline) in [
            ("connect timed out", "No answer in time"),
            ("get_metrics: no reply within 5000 ms", "No answer in time"),
            ("something the classifier has not seen", "Connection failed"),
        ] {
            let mut app = wizard_app();
            fill_wizard(&mut app, "h", "ws://10.0.0.5/ws", SENTINEL);
            deliver_probe(&mut app, Err(err.into()));
            let j = joined(&render(&mut app, 960.0, 1000.0));
            assert!(j.contains(headline), "{err}: missing {headline}:\n{j}");
            for word in ["IP", "network", "port", "agent"] {
                assert!(j.contains(word), "{err}: guidance misses {word}:\n{j}");
            }
            assert!(j.contains("Open logs"), "{err}: no route to the logs:\n{j}");
            assert!(
                j.contains("Copy support summary"),
                "{err}: no support summary:\n{j}"
            );
        }
    }

    #[test]
    fn editing_after_a_green_test_keeps_save_locked() {
        let mut app = wizard_app();
        fill_wizard(&mut app, "h", "ws://127.0.0.1:1/ws", SENTINEL);
        deliver_probe(&mut app, Ok("fakehost".into()));
        let _ = render(&mut app, 960.0, 1000.0); // green Test lands here
        assert!(
            app.onboard
                .as_ref()
                .is_some_and(|ob| ob.probes.passed(&app.onboard_current())),
            "green Test should be recorded for these exact values"
        );
        // Edit the token: the Test no longer covers what Save would store.
        app.onboard.as_mut().unwrap().token = format!("{SENTINEL}-edited");
        let t = render(&mut app, 960.0, 1000.0);
        assert!(
            t.iter()
                .any(|x| x.contains("fields changed since the last green Test")),
            "no stale-Test note after an edit: {t:?}"
        );
        assert!(
            !app.onboard_save_gate(),
            "edited values must not pass the old Test"
        );
    }

    #[test]
    fn stale_probe_completion_does_not_unlock_save() {
        let mut app = wizard_app();
        fill_wizard(&mut app, "h", "ws://127.0.0.1:1/ws", SENTINEL);
        let tx = start_stale_probe(&mut app);
        // The user edits the token while the probe is in flight.
        app.onboard.as_mut().unwrap().token = format!("{SENTINEL}-typed-later");
        // The old probe now completes green.
        tx.send(Ok("stalehost".into()))
            .expect("deliver stale completion");
        let t = render(&mut app, 960.0, 1000.0);
        let j = joined(&t);
        let probes = &app.onboard.as_ref().expect("wizard open").probes;
        assert!(probes.has_pass(), "the green Test is recorded");
        assert!(
            !probes.passed(&app.onboard_current()),
            "a stale completion must not cover edited values"
        );
        assert!(
            j.contains("fields changed since the last green Test"),
            "no stale note:\n{j}"
        );
        assert!(
            j.contains("connected: stalehost"),
            "the completion is still reported:\n{j}"
        );
        assert!(
            !app.onboard_save_gate(),
            "a stale completion must not unlock Save"
        );
    }

    /// The same rule as the edited-token case, for the other field a Test is
    /// keyed by: an address edited while the Test is in flight is not covered
    /// by its result, and the note says why Save is still locked.
    #[test]
    fn editing_the_address_after_a_green_test_keeps_save_locked() {
        let mut app = wizard_app();
        fill_wizard(&mut app, "h", "ws://127.0.0.1:1/ws", SENTINEL);
        deliver_probe(&mut app, Ok("fakehost".into()));
        let _ = render(&mut app, 960.0, 1000.0);
        assert!(app.onboard_save_gate(), "setup: the Test passed");

        app.onboard.as_mut().unwrap().url = "ws://127.0.0.1:2/ws".into();
        let t = joined(&render(&mut app, 960.0, 1000.0));
        assert!(
            !app.onboard_save_gate(),
            "an edited address must not pass the old Test"
        );
        assert!(
            t.contains("fields changed since the last green Test"),
            "no stale note after editing the address:\n{t}"
        );
        // The pass is still recorded, so the pane can explain the lock instead
        // of looking like no Test ever ran.
        assert!(app.onboard.as_ref().unwrap().probes.has_pass());
    }

    /// A Test the user ran again replaces the one already in flight: the
    /// abandoned probe's result has nowhere to land, so it can neither unlock
    /// Save nor mark the run Test green.
    #[test]
    fn a_replaced_test_cannot_land_its_completion() {
        let mut app = wizard_app();
        fill_wizard(&mut app, "h", "ws://127.0.0.1:1/ws", SENTINEL);
        let abandoned = start_stale_probe(&mut app);
        // The user edits the address and runs Test again: the second Test owns
        // the channel now, exactly as `onboard_test()` replaces it.
        app.onboard.as_mut().unwrap().url = "ws://127.0.0.9:45976/ws".into();
        let second = app.onboard_current();
        let (tx, rx) = std::sync::mpsc::channel();
        {
            let ob = app.onboard.as_mut().expect("wizard open");
            ob.rx = Some(rx);
            ob.testing = true;
            start_onboard_probe(ob, &second.name, &second.url, &second.token);
        }
        // The abandoned probe now answers green. Replacing `rx` dropped the
        // channel it would land on, which is the point: there is no reader, so
        // the result can neither unlock Save nor mark the run Test green.
        assert!(
            abandoned.send(Ok("firsthost".into())).is_err(),
            "the replaced probe must have no receiver left"
        );
        let t = joined(&render(&mut app, 960.0, 1000.0));
        assert!(
            !app.onboard_save_gate(),
            "an abandoned probe's completion must not unlock Save:\n{t}"
        );
        assert!(
            !app.onboard.as_ref().unwrap().probes.has_pass(),
            "nothing was recorded for the second Test yet"
        );

        // The run Test's own result is the one that counts.
        tx.send(Ok("secondhost".into()))
            .expect("deliver the live completion");
        let t = joined(&render(&mut app, 960.0, 1000.0));
        assert!(
            app.onboard_save_gate(),
            "the Test that owns the channel must unlock Save:\n{t}"
        );
        assert!(t.contains("connected: secondhost"), "wrong host:\n{t}");
    }

    /// Picking a discovered host while a Test is in flight abandons that Test:
    /// its late completion — green or failed — must not be reported on the
    /// wizard, must not mark the new host tested, and must not write a log
    /// line. Walked through the real entry point (the "Use this host" click),
    /// for both result kinds.
    #[test]
    fn a_discovery_pick_ignores_the_abandoned_tests_completion() {
        for late in [
            Ok::<String, String>("oldhost".into()),
            Err("get_metrics: connect failed ws://192.0.2.10:45976/ws".to_string()),
        ] {
            let (_creds, dir) = isolated_state("pick-abandon");
            let log = dir.join("ebbtop.log");
            store::set_test_log(Some(log.clone()));
            let mut app = wizard_app();
            fill_wizard(&mut app, "old", "ws://192.0.2.10:45976/ws", SENTINEL);
            {
                let ob = app.onboard.as_mut().expect("wizard open");
                ob.discovery.agents = vec![agent("host-a", "0.2.8", "192.0.2.15", 45976)];
                ob.discovery.finished = true;
            }
            let abandoned = start_stale_probe(&mut app);

            let ctx = egui::Context::default();
            style(&ctx);
            let (w, h) = (960.0f32, 1000.0f32);
            frame(&ctx, &mut app, w, h, vec![]);
            let shapes = frame(&ctx, &mut app, w, h, vec![]);
            let target = text_rects(&shapes)
                .into_iter()
                .find(|(s, _)| s == "Use this host")
                .unwrap_or_else(|| panic!("no Use this host control: {:?}", texts(&shapes)))
                .1
                .center();
            let btn = |pressed: bool| egui::Event::PointerButton {
                pos: target,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: Default::default(),
            };
            frame(
                &ctx,
                &mut app,
                w,
                h,
                vec![egui::Event::PointerMoved(target)],
            );
            frame(&ctx, &mut app, w, h, vec![btn(true)]);
            let _ = frame(&ctx, &mut app, w, h, vec![btn(false)]);

            let ob = app.onboard.as_ref().expect("wizard open");
            assert_eq!(ob.url, "ws://192.0.2.15:45976/ws", "setup: host picked");
            // Layer 1: the abandoned Test's channel went with the host.
            assert!(
                abandoned.send(late.clone()).is_err(),
                "the abandoned Test must have no receiver left: {late:?}"
            );
            // Layer 2: even a completion forced onto the poll settles against
            // nothing, because the record was reset.
            let _ = deliver_unsolicited(&mut app, late.clone());
            let t = joined(&texts(&frame(&ctx, &mut app, w, h, vec![])));
            for bad in ["connected: oldhost", "Connection failed", "192.0.2.10"] {
                assert!(
                    !t.contains(bad),
                    "{late:?}: a completion for the left host surfaced ({bad}):\n{t}"
                );
            }
            let ob = app.onboard.as_ref().expect("wizard open");
            assert!(!ob.probes.has_pass(), "no Test passed for the new host");
            assert!(ob.failure.is_none(), "no failure belongs to the new host");
            assert!(!app.onboard_save_gate(), "Save must stay locked");
            let written = std::fs::read_to_string(&log).unwrap_or_default();
            assert!(
                !written.contains("onboarding test ok") && !written.contains("probe "),
                "{late:?}: the abandoned completion was logged:\n{written}"
            );
            store::set_test_log(None);
            clear_isolated_state(&dir);
        }
    }

    /// The pairing entry point applies the same rule: a `/pair` exchange that
    /// lands on a different host abandons the Test in flight for the previous
    /// one, so neither a late success nor a late error is reported or logged
    /// against the newly paired host.
    #[test]
    fn a_pairing_exchange_ignores_the_abandoned_tests_completion() {
        for late in [
            Ok::<String, String>("oldhost".into()),
            Err("get_metrics: connect failed ws://192.0.2.10:45976/ws".to_string()),
        ] {
            let (creds, dir) = isolated_state("pair-abandon");
            let log = dir.join("ebbtop.log");
            store::set_test_log(Some(log.clone()));
            let mut app = wizard_app();
            fill_wizard(&mut app, "old", "ws://192.0.2.10:45976/ws", SENTINEL);
            let abandoned = start_stale_probe(&mut app);

            app.onboard_paired(
                "host-a",
                "ws://192.0.2.15:45976/ws",
                PairOutcome {
                    token: issued_token(),
                    host: "host-a".into(),
                    agent_version: "0.2.8".into(),
                    scope: "read_only".into(),
                },
            );
            assert!(
                abandoned.send(late.clone()).is_err(),
                "the abandoned Test must have no receiver left: {late:?}"
            );
            let _ = deliver_unsolicited(&mut app, late.clone());
            let t = joined(&render(&mut app, 960.0, 1000.0));
            for bad in ["connected: oldhost", "Connection failed", "192.0.2.10"] {
                assert!(
                    !t.contains(bad),
                    "{late:?}: a completion for the left host surfaced ({bad}):\n{t}"
                );
            }
            let ob = app.onboard.as_ref().expect("wizard open");
            assert!(
                !ob.probes.has_pass(),
                "a pairing must not inherit the old host's Test"
            );
            assert!(
                ob.failure.is_none(),
                "no failure belongs to the paired host"
            );
            assert!(!app.onboard_save_gate(), "Save stays locked until a Test");
            let written = std::fs::read_to_string(&log).unwrap_or_default();
            assert!(
                !written.contains("onboarding test ok") && !written.contains("probe "),
                "{late:?}: the abandoned completion was logged:\n{written}"
            );
            store::set_test_log(None);
            let _ = creds;
            clear_isolated_state(&dir);
        }
    }

    /// The platform store refusing on the wizard's Save must not block a first
    /// run: the source is saved, the session keeps the token, and the client is
    /// told that is where the credential lives now.
    #[test]
    fn a_keychain_refusal_on_wizard_save_keeps_the_token_for_the_session() {
        let (creds, dir) = isolated_state("onboard-refused");
        store::set_test_store_error(Some("locked keyring".into()));
        let mut app = wizard_app();
        let token = issued_token();
        fill_wizard(&mut app, "source-b", "ws://192.0.2.9:45976/ws", &token);
        deliver_probe(&mut app, Ok("labhost".into()));
        let _ = render(&mut app, 960.0, 1000.0);
        assert!(app.onboard_save_gate(), "setup: the Test passed");

        app.onboard_save(&egui::Context::default());
        assert!(app.onboard.is_none(), "a refused store must not block Save");
        assert_eq!(app.cfg.sources.len(), 1, "the source was saved");
        assert_eq!(
            store::load_token_for("source-b").0,
            None,
            "the store refused, so nothing was stored"
        );
        assert_eq!(
            app.token.as_deref(),
            Some(token.as_str()),
            "the session must keep the token it could not store"
        );
        assert_eq!(app.token_src, TokenSource::Error("locked keyring".into()));
        assert!(
            !app.support_summary_text().contains(&token),
            "the support summary carried the token"
        );
        store::set_test_store_error(None);
        let _ = creds;
        clear_isolated_state(&dir);
    }

    /// A source switch while a Test is in flight must not mark the source that
    /// becomes active green: the result belongs to the URL it was probed for.
    #[test]
    fn a_source_switch_mid_test_does_not_mark_the_other_source_green() {
        let (_creds, dir) = isolated_state("switch-mid-test");
        let mut app = App::with(two_source_cfg(), Some("t".into()), TokenSource::Env, None);
        app.onboard = None;
        let tested = app.cfg.sources[0].url.clone();
        let other = app.cfg.sources[1].url.clone();
        app.start_probe(0);
        // The user switches the active source before the Test lands.
        app.cfg.active = 1;
        let (tx, rx) = std::sync::mpsc::channel();
        tx.send(Ok("host0".into())).expect("queue the result");
        app.test_rx = Some(rx);
        app.testing = true;
        app.poll_source_test();
        assert!(
            app.is_probe_green(&tested),
            "the pass belongs to the source the Test was started for"
        );
        assert!(
            !app.is_probe_green(&other),
            "the switch must not credit the new active source with the pass"
        );
        clear_isolated_state(&dir);
    }

    /// An upgrade keeps working: a credential stored by an earlier version is
    /// read back on launch, with no Test this session, and a Save that types
    /// nothing must not drop it.
    #[cfg(not(feature = "store"))]
    #[test]
    fn editing_the_address_bumps_the_selection_generation_and_drops_the_push() {
        let (_creds, _dir) = isolated_state("address-bump");
        let mut app = App::with(
            two_source_cfg(),
            Some(seed_token()),
            TokenSource::Keyring,
            None,
        );
        app.onboard = None;
        let before = app.selection_generation.load(Ordering::SeqCst);
        app.url_edit = "ws://10.9.9.9:45976/ws".to_string();
        app.save_settings(&egui::Context::default());
        let after = app.selection_generation.load(Ordering::SeqCst);
        assert!(
            after > before,
            "an edited address must start a new selection generation"
        );
        let sel = app
            .agent_upgrade
            .selection()
            .expect("the session re-binds to the edited address");
        assert_eq!(
            sel.generation, after,
            "the push state must be bound to the new generation, not the old one"
        );
        assert_eq!(
            sel.source,
            agent_upgrade::SourceId::new("lab", "ws://10.9.9.9:45976/ws"),
            "the push state must be bound to the edited address"
        );
        assert_eq!(
            app.agent_upgrade.phase(),
            &agent_upgrade::Phase::Idle,
            "no push state survives an address edit"
        );
    }

    #[test]
    fn an_existing_stored_credential_survives_an_upgrade_and_a_blank_save() {
        let (creds, dir) = isolated_state("upgrade-cred");
        let cfg = two_source_cfg();
        // The source a blank Save writes is the one being edited below, so the
        // credential has to be seeded for THAT source. Seeding a name the
        // fixture does not carry makes the post-save assertion vacuous: nothing
        // would touch it, so it could never fail.
        let target = cfg.sources[1].name.clone();
        store::save_token_for(&target, &seed_token()).expect("seed a stored credential");
        let mut app = App::with(cfg, Some(seed_token()), TokenSource::Keyring, None);
        app.onboard = None;
        assert!(
            !app.source_probes.has_pass(),
            "no Test has run this session"
        );
        assert_eq!(app.token.as_deref(), Some(seed_token().as_str()));

        // A blank Save (address untouched, no token typed) must leave the
        // credential exactly where it was.
        app.url_edit = app.cfg.sources[1].url.clone();
        assert_eq!(
            store::load_token_for(&target).0.as_deref(),
            Some(seed_token().as_str()),
            "the seeded credential is missing before the blank Save"
        );
        app.save_settings(&egui::Context::default());
        assert_eq!(
            store::load_token_for(&target).0.as_deref(),
            Some(seed_token().as_str()),
            "a blank Save dropped the stored credential"
        );
        assert_eq!(app.token_src, TokenSource::Keyring);

        // The other half of the pass condition: a real launch reads the
        // credential back. `App::with` above injects it, so without this the
        // "survives an upgrade" claim rests on a constructor no launch uses.
        store::save_config(&app.cfg).expect("persist the config");
        let relaunched = App::new(egui::Context::default());
        assert_eq!(
            relaunched.token.as_deref(),
            Some(seed_token().as_str()),
            "a launch did not read the stored credential back"
        );
        assert_eq!(relaunched.token_src, TokenSource::Keyring);
        assert_eq!(
            relaunched.cfg.active_source().map(|s| s.name.as_str()),
            Some(target.as_str()),
            "the launch must activate the source the credential was stored for"
        );

        let _ = creds;
        clear_isolated_state(&dir);
    }

    #[test]
    fn failed_test_never_writes_the_token_to_the_log() {
        let dir = std::env::temp_dir().join(format!("ebbtop-e4-log-{}", std::process::id()));
        let log = dir.join("ebbtop.log");
        let _ = std::fs::remove_dir_all(&dir);
        store::set_test_log(Some(log.clone()));
        let mut app = wizard_app();
        fill_wizard(&mut app, "h", "ws://10.0.0.5/ws", SENTINEL);
        app.token = Some(SENTINEL.to_string());
        // An error that a careless library could have built from the URL.
        deliver_probe(
            &mut app,
            Err(format!(
                "get_metrics: connect failed ws://h/ws?token={SENTINEL}"
            )),
        );
        let _ = render(&mut app, 960.0, 1000.0);
        store::set_test_log(None);
        let written = std::fs::read_to_string(&log).expect("a log line for the failed probe");
        assert!(written.contains("probe"), "no classified line: {written}");
        assert!(
            !written.contains(SENTINEL),
            "log leaked the token:\n{written}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn support_summary_from_the_app_carries_no_token_or_address() {
        let cfg = Config {
            sources: vec![store::Source {
                name: "host-lab".into(),
                url: format!("ws://10.9.9.9:45976/ws?token={SENTINEL}"),
                ..Default::default()
            }],
            ..Default::default()
        };
        let mut app = App::with(cfg, Some(SENTINEL.to_string()), TokenSource::Env, None);
        // An auth refusal whose detail quotes the connect URL: both the
        // address and the token must be gone from the summary.
        app.source_failure = Some(client::Diagnosis::from_error(&format!(
            "get_metrics: agent closed the connection before replying ws://10.9.9.9:45976/ws?token={SENTINEL}"
        )));
        let s = app.support_summary_text();
        assert!(!s.contains(SENTINEL), "summary leaked the token:\n{s}");
        assert!(!s.contains("10.9.9.9"), "summary leaked the address:\n{s}");
        assert!(
            s.contains("Closed right after the handshake"),
            "summary lost the classified failure:\n{s}"
        );
        assert!(
            s.contains("endpoint: ws, default port, /ws"),
            "summary lost the endpoint shape:\n{s}"
        );
        assert!(
            s.contains(&format!("version: {}", version::current_version())),
            "no version:\n{s}"
        );
    }

    #[test]
    fn settings_connection_offers_logs_and_the_support_summary() {
        let mut app = App::with(two_source_cfg(), Some("t".into()), TokenSource::Env, None);
        app.settings_open = true;
        app.settings_tab = SettingsTab::Connection;
        let t = render(&mut app, 960.0, 1000.0);
        let j = joined(&t);
        assert!(j.contains("Open logs"), "no logs link:\n{j}");
        assert!(
            j.contains("Copy support summary"),
            "no support summary:\n{j}"
        );
        assert!(j.contains("log: "), "no log path shown:\n{j}");
    }

    #[test]
    fn sources_tab_shows_the_classified_failure_of_a_saved_source() {
        let mut app = App::with(two_source_cfg(), Some("t".into()), TokenSource::Env, None);
        app.settings_open = true;
        app.settings_tab = SettingsTab::Sources;
        app.source_failure = Some(client::Diagnosis::from_error(
            "get_metrics: agent closed the connection before replying",
        ));
        let t = render(&mut app, 960.0, 1000.0);
        let j = joined(&t);
        assert!(
            j.contains("Closed right after the handshake"),
            "no headline:\n{j}"
        );
        assert!(j.contains("re-copy the token"), "no action:\n{j}");
        // F1 on the Settings surface: same uncertainty text, same endpoint
        // identity check as the wizard.
        assert!(
            j.contains("infers"),
            "settings block claims confirmation:\n{j}"
        );
        assert!(
            j.contains("another WebSocket service"),
            "settings block hides the non-agent case:\n{j}"
        );
        assert!(
            j.contains("host and port point at the EbbTop agent"),
            "settings block has no identity check:\n{j}"
        );
        assert!(j.contains("Open logs"), "no logs link:\n{j}");
    }

    #[test]
    fn failure_block_fits_the_wizard_window() {
        // The guidance is long. The wizard is not resizable, so it must wrap
        // inside the window instead of widening it past the screen edge —
        // including at the app's minimum window size.
        for (w, h) in [(960.0f32, 1000.0f32), (480.0, 420.0)] {
            // The close-after-handshake guidance is the longest block.
            for err in [
                "connect timed out",
                "get_metrics: agent closed the connection before replying",
            ] {
                let mut app = wizard_app();
                fill_wizard(&mut app, "h", "ws://10.0.0.5/ws", SENTINEL);
                deliver_probe(&mut app, Err(err.into()));
                let ctx = egui::Context::default();
                style(&ctx);
                let shapes = frame(&ctx, &mut app, w, h, vec![]);
                for (s, r) in text_rects(&shapes) {
                    assert!(
                        r.left() >= -1.0 && r.right() <= w + 1.0,
                        "{w}x{h}: label overflows the window: {s:?} at {r:?}"
                    );
                }
            }
        }
    }

    /// Read-back evidence: the actual rendered wizard frame for each failure
    /// class. Run explicitly:
    ///   cargo test -p ebbtop-gui e4_guidance_evidence -- --ignored --nocapture
    #[test]
    #[ignore]
    fn e4_guidance_evidence() {
        for (label, err) in [
            (
                "close after the handshake",
                "get_metrics: agent closed the connection before replying",
            ),
            (
                "unreachable endpoint",
                "get_metrics: IO error: Connection refused (os error 111)",
            ),
            ("timeout", "connect timed out"),
            ("ambiguous", "get_metrics: no answer, cause unknown"),
        ] {
            let mut app = wizard_app();
            fill_wizard(&mut app, "h", "ws://10.0.0.5/ws", SENTINEL);
            deliver_probe(&mut app, Err(err.into()));
            let j = joined(&render(&mut app, 960.0, 1000.0));
            println!("=== {label}: rendered wizard frame ===\n{j}\n");
            let d = app
                .onboard
                .as_ref()
                .and_then(|ob| ob.failure.clone())
                .expect("failure is shown");
            assert!(j.contains(d.headline()), "{label}: headline not rendered");
            assert!(
                j.contains(d.next_action()),
                "{label}: next action not rendered"
            );
            assert!(!j.contains(SENTINEL), "{label}: token rendered");
            if label == "close after the handshake" {
                // The rendered frame, not just the core string, carries the
                // inference and the non-agent close possibility.
                assert!(
                    j.contains("another WebSocket service"),
                    "{label}: non-agent case not rendered"
                );
                assert!(
                    j.contains("host and port point at the EbbTop agent"),
                    "{label}: identity check not rendered"
                );
            }
        }
        println!(
            "=== support summary (no failure) ===\n{}",
            wizard_app().support_summary_text()
        );
    }

    // ---- P3b: discovery list and pairing-code entry ----------------------

    use ebbtop_core::pairing::{DiscoveredAgent, PairError, PairFailure};

    fn agent(name: &str, version: &str, addr: &str, port: u16) -> DiscoveredAgent {
        DiscoveredAgent {
            addr: addr.to_string(),
            port,
            name: name.to_string(),
            agent_version: version.to_string(),
            nonce: format!("nonce-{name}"),
        }
    }

    /// A 64-hex credential shape built at run time: no compile-time literal
    /// in this file looks like a secret.
    fn issued_token() -> String {
        let digit = [
            '0', 'f', '1', 'e', '2', 'd', '3', 'c', '4', 'b', '5', 'a', '6', '9', '7', '8',
        ];
        (0..64).map(|i| digit[i % digit.len()]).collect()
    }

    /// A different well-shaped token, for tests that need an existing stored
    /// credential distinct from `issued_token()`.
    fn seed_token() -> String {
        let digit = [
            'a', '0', 'b', '1', 'c', '2', 'd', '3', 'e', '4', 'f', '5', '6', '7', '8', '9',
        ];
        (0..64).map(|i| digit[i % digit.len()]).collect()
    }

    /// Point config + credential writes at temp files for this thread, so a
    /// test that saves a source never edits the operator's own state.
    fn isolated_state(tag: &str) -> (store::TestCredentials, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!("ebbtop-p3b-{}-{tag}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("temp dir");
        store::set_test_config(Some(dir.join("config.json")));
        let creds: store::TestCredentials = Default::default();
        store::set_test_credentials(Some(creds.clone()));
        (creds, dir)
    }

    fn clear_isolated_state(dir: &std::path::Path) {
        store::set_test_config(None);
        store::set_test_credentials(None);
        store::set_test_log(None);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn wizard_lists_discovered_agents_with_name_version_and_address() {
        let mut app = wizard_app();
        {
            let ob = app.onboard.as_mut().expect("wizard open");
            ob.discovery.agents = vec![
                agent("host-lab", "0.2.8", "10.0.0.5", 45976),
                agent("pi", "0.2.7", "10.0.0.22", 45977),
            ];
            ob.discovery.finished = true;
        }
        let t = joined(&render(&mut app, 960.0, 1000.0));
        // Name, version and address for every discovered agent.
        for s in [
            "host-lab",
            "v0.2.8",
            "10.0.0.5:45976",
            "pi",
            "v0.2.7",
            "10.0.0.22:45977",
            "Use this host",
        ] {
            assert!(t.contains(s), "{s} missing from the discovered list:\n{t}");
        }
        // The scan's real limit is stated, and the manual path is still on
        // screen next to the list (discovery is a convenience, not a gate).
        assert!(t.contains("does not cross"), "scan limit not stated:\n{t}");
        assert!(
            t.contains("Or enter the address yourself"),
            "manual path missing:\n{t}"
        );
        // No scan has been run, so the "nothing answered" result is not shown.
        assert!(
            !t.contains("No agent answered"),
            "empty state before any scan:\n{t}"
        );
    }

    #[test]
    fn wizard_keeps_the_manual_path_first_class() {
        let (creds, dir) = isolated_state("manual");
        let mut app = wizard_app();
        let t = joined(&render(&mut app, 960.0, 1000.0));
        for s in [
            "Find agents on this network",
            "Or enter the address yourself",
            "Name",
            "URL",
            "Token",
            "Test",
            "Save and connect",
            "Use a pairing code",
            "Skip",
        ] {
            assert!(t.contains(s), "{s} missing from the wizard:\n{t}");
        }
        // The manual token path still reaches a green Test and Save, with no
        // discovery and no pairing involved.
        fill_wizard(&mut app, "h", "ws://127.0.0.1:1/ws", SENTINEL);
        deliver_probe(&mut app, Ok("manualhost".into()));
        let _ = render(&mut app, 960.0, 1000.0);
        assert!(
            app.onboard_save_gate(),
            "a manual green Test must unlock Save"
        );
        let ctx = egui::Context::default();
        app.onboard_save(&ctx);
        assert_eq!(app.cfg.sources.len(), 1);
        assert_eq!(app.cfg.sources[0].name, "h");
        assert_eq!(store::load_token_for("h").0.as_deref(), Some(SENTINEL));
        assert!(
            creds
                .borrow()
                .iter()
                .any(|(u, t)| u == "h" && t == SENTINEL)
        );
        clear_isolated_state(&dir);
    }

    #[test]
    fn wizard_pick_opens_the_pairing_prompt_for_the_discovered_host() {
        let mut app = wizard_app();
        {
            let ob = app.onboard.as_mut().expect("wizard open");
            ob.discovery.agents = vec![
                agent("host-lab", "0.2.8", "10.0.0.5", 45976),
                agent("pi", "0.2.7", "10.0.0.22", 45976),
            ];
            ob.discovery.finished = true;
        }
        let ctx = egui::Context::default();
        style(&ctx);
        let (w, h) = (960.0f32, 1000.0f32);
        // A window lays out on its first frame, so measure it on the second.
        frame(&ctx, &mut app, w, h, vec![]);
        // Click the first "Use this host": the control must act, not just draw.
        let shapes = frame(&ctx, &mut app, w, h, vec![]);
        let target = text_rects(&shapes)
            .into_iter()
            .find(|(s, _)| s == "Use this host")
            .unwrap_or_else(|| panic!("no Use this host control: {:?}", texts(&shapes)))
            .1
            .center();
        let btn = |pressed: bool| egui::Event::PointerButton {
            pos: target,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: Default::default(),
        };
        frame(
            &ctx,
            &mut app,
            w,
            h,
            vec![egui::Event::PointerMoved(target)],
        );
        frame(&ctx, &mut app, w, h, vec![btn(true)]);
        let t = joined(&texts(&frame(&ctx, &mut app, w, h, vec![btn(false)])));

        let ob = app.onboard.as_ref().expect("wizard open");
        let p = ob
            .pair
            .as_ref()
            .expect("picking a host must open the code prompt");
        assert_eq!(p.name, "host-lab");
        assert_eq!(p.url, "ws://10.0.0.5:45976/ws");
        // The fields were prefilled from the reply, and the prompt asks for
        // the six-digit code: name/version/address were already chosen.
        assert_eq!(ob.name, "host-lab");
        assert_eq!(ob.url, "ws://10.0.0.5:45976/ws");
        for s in [
            "Pair with host-lab",
            "Pairing code",
            "Pair",
            "ebbtop-agent --pair",
        ] {
            assert!(t.contains(s), "{s} missing from the pair step:\n{t}");
        }
    }

    #[test]
    fn wizard_pair_step_renders_the_code_entry() {
        let mut app = wizard_app();
        app.onboard.as_mut().unwrap().pair =
            Some(Pairing::for_address("host-lab", "ws://10.0.0.5/ws"));
        let t = joined(&render(&mut app, 960.0, 1000.0));
        for s in ["Pair with host-lab", "Pairing code", "Pair"] {
            assert!(t.contains(s), "{s} missing:\n{t}");
        }
        assert!(
            t.contains("ws://10.0.0.5:45976/ws"),
            "prompt address missing:\n{t}"
        );
        assert!(t.contains("6-digit code"), "no code instruction:\n{t}");
    }

    #[test]
    fn wizard_pair_refusals_render_each_e4_action() {
        // Every refusal class the accepted contract defines, plus the
        // transport classes, rendered with its own headline and next action.
        let cases = [
            (
                Some((404, "no pending pairing code")),
                PairFailure::NoPendingCode,
            ),
            (
                Some((403, "invalid pairing code")),
                PairFailure::InvalidCode,
            ),
            (
                Some((403, "pairing code expired")),
                PairFailure::ExpiredCode,
            ),
            (Some((429, "too many attempts")), PairFailure::LockedOut),
            (Some((400, "bad pair request")), PairFailure::BadRequest),
            (None, PairFailure::Unreachable),
            (None, PairFailure::Timeout),
            (None, PairFailure::NotAgent),
            (None, PairFailure::Ambiguous),
        ];
        let transport = |k: PairFailure| match k {
            PairFailure::Unreachable => "error sending request: Connection refused (os error 111)",
            PairFailure::Timeout => "error sending request: operation timed out",
            PairFailure::NotAgent => "HTTP format error: invalid status",
            _ => "something the classifier has not seen",
        };
        for (status, want) in cases {
            let mut app = wizard_app();
            let mut p = Pairing::for_address("host-lab", "ws://10.0.0.5/ws");
            let err = match status {
                Some((s, body)) => PairError::from_status(s, body),
                None => PairError::from_transport(transport(want)),
            };
            assert_eq!(err.kind, want, "setup: {status:?}");
            p.error = Some(err.clone());
            app.onboard.as_mut().unwrap().pair = Some(p);
            let t = joined(&render(&mut app, 960.0, 1000.0));
            assert!(
                t.contains(err.headline()),
                "{:?}: headline missing:\n{t}",
                want.tag()
            );
            assert!(
                t.contains(err.next_action()),
                "{:?}: next action missing:\n{t}",
                want.tag()
            );
            assert!(
                t.contains(&format!("detail: {}", err.detail)),
                "{:?}: detail missing:\n{t}",
                want.tag()
            );
            // The prompt's own code field is empty here, so a rendered code
            // would be an echo from the failure text: there must not be one.
            assert!(
                !t.contains("123456"),
                "{:?}: code echoed in the UI:\n{t}",
                want.tag()
            );
        }
    }

    #[test]
    fn pairing_stores_the_token_then_test_and_save_run_unchanged() {
        let (creds, dir) = isolated_state("paired");
        let log = dir.join("ebbtop.log");
        store::set_test_log(Some(log.clone()));
        let token = issued_token();

        let mut app = wizard_app();
        app.onboard_paired(
            "host-lab",
            "ws://10.0.0.5:45976/ws",
            PairOutcome {
                token: token.clone(),
                host: "host-lab".into(),
                agent_version: "0.2.8".into(),
                scope: "read_only".into(),
            },
        );
        {
            let ob = app.onboard.as_ref().expect("wizard open");
            assert_eq!(ob.name, "host-lab");
            assert_eq!(ob.url, "ws://10.0.0.5:45976/ws");
            assert!(
                ob.token.is_empty(),
                "the issued token must stay out of the field"
            );
            assert_eq!(ob.issued.as_deref(), Some(token.as_str()));
            assert!(ob.pair.is_none(), "the prompt closes on success");
        }
        // It was written to the existing per-host credential store under the
        // source name, and nowhere else.
        assert_eq!(
            store::load_token_for("host-lab").0.as_deref(),
            Some(token.as_str())
        );

        // The Save gate is unchanged: a paired credential is not a green Test.
        assert!(
            !app.onboard_save_gate(),
            "pairing must not unlock Save by itself"
        );
        let t = joined(&render(&mut app, 960.0, 1000.0));
        assert!(!t.contains(&token), "the token rendered:\n{t}");
        assert!(
            t.contains("credential: issued by pairing"),
            "no credential note:\n{t}"
        );
        assert!(
            t.contains("Save unlocks after a green Test"),
            "gate note missing:\n{t}"
        );
        assert!(
            t.contains("Test to unlock Save"),
            "next action missing:\n{t}"
        );

        // Test -> Save is the existing flow: a green Test of these exact
        // values unlocks Save, and Save stores the source with the same token.
        deliver_probe(&mut app, Ok("host-lab".into()));
        let _ = render(&mut app, 960.0, 1000.0);
        assert!(
            app.onboard_save_gate(),
            "a green Test of the paired values unlocks Save"
        );
        let ctx = egui::Context::default();
        app.onboard_save(&ctx);
        assert!(app.onboard.is_none(), "save completes the wizard");
        assert_eq!(app.cfg.sources.len(), 1);
        assert_eq!(app.cfg.sources[0].url, "ws://10.0.0.5:45976/ws");
        assert_eq!(
            app.cfg.sources[0].scope,
            client::Scope::ReadOnly,
            "the wizard carries the /pair scope to the saved source"
        );
        assert_eq!(
            store::load_token_for("host-lab").0.as_deref(),
            Some(token.as_str())
        );
        assert_eq!(
            creds.borrow().len(),
            2,
            "pairing + save both wrote the one entry"
        );

        // The log records the class and host, never the secret or the code.
        let logged = std::fs::read_to_string(&log).unwrap_or_default();
        assert!(
            logged.contains("pairing ok host=host-lab"),
            "no pairing log line:\n{logged}"
        );
        assert!(!logged.contains(&token), "token logged:\n{logged}");
        assert!(!logged.contains("read_only") || !logged.contains(&token));
        clear_isolated_state(&dir);
    }

    #[test]
    fn typing_a_token_overrides_the_paired_credential() {
        let (creds, dir) = isolated_state("override");
        let mut app = wizard_app();
        app.onboard_paired(
            "host-lab",
            "ws://10.0.0.5:45976/ws",
            PairOutcome {
                token: issued_token(),
                host: "host-lab".into(),
                agent_version: "0.2.8".into(),
                scope: "read_only".into(),
            },
        );
        // The user pastes a token instead: the typed value is what Test/Save
        // will use, and the paired credential stops standing in.
        app.onboard.as_mut().unwrap().token = "typed-token".into();
        assert_eq!(app.onboard_current().token, "typed-token");
        assert!(
            !app.onboard_save_gate(),
            "an edit after pairing cannot inherit a Test"
        );
        let _ = creds;
        clear_isolated_state(&dir);
    }

    #[test]
    fn settings_sources_pairs_a_new_host_through_the_same_flow() {
        let (creds, dir) = isolated_state("settings");
        let mut app = App::with(two_source_cfg(), Some("t".into()), TokenSource::Env, None);
        app.settings_open = true;
        app.settings_tab = SettingsTab::Sources;
        {
            app.pair_discovery.agents = vec![agent("host-lab", "0.2.8", "10.0.0.5", 45976)];
            app.pair_discovery.finished = true;
        }
        let t = joined(&render(&mut app, 960.0, 1000.0));
        for s in [
            "Pair a new host",
            "Find agents on this network",
            "host-lab",
            "v0.2.8",
            "10.0.0.5:45976",
            "Use this host",
            "Pair with code",
            "Address",
        ] {
            assert!(t.contains(s), "{s} missing from Settings > Sources:\n{t}");
        }

        // Picking a discovered host opens the same code prompt as the wizard.
        app.pair_new = Some(Pairing::for_agent(&app.pair_discovery.agents[0].clone()));
        let t = joined(&render(&mut app, 960.0, 1000.0));
        assert!(
            t.contains("Pair with host-lab"),
            "no code prompt in Settings:\n{t}"
        );
        assert!(
            t.contains("Pairing code"),
            "no code field in Settings:\n{t}"
        );

        // A refusal renders the same E4 block here, not a generic failure.
        app.pair_new.as_mut().unwrap().error =
            Some(PairError::from_status(403, "invalid pairing code"));
        let t = joined(&render(&mut app, 960.0, 1000.0));
        assert!(
            t.contains("Pairing code not accepted"),
            "refusal headline missing:\n{t}"
        );
        assert!(
            t.contains("Re-type the six digits"),
            "refusal action missing:\n{t}"
        );

        // A success adds the source under a free name and stores its token;
        // "host-lab" is taken by the existing fixture, so it suffixes.
        let token = issued_token();
        let ctx = egui::Context::default();
        app.settings_paired(
            &ctx,
            "ws://10.0.0.5:45976/ws",
            PairOutcome {
                token: token.clone(),
                host: "host-lab".into(),
                agent_version: "0.2.8".into(),
                scope: "read_only".into(),
            },
        );
        assert!(app.pair_new.is_none(), "the prompt closes on success");
        assert_eq!(app.cfg.sources.len(), 3, "the paired host was added");
        let added = app
            .cfg
            .sources
            .iter()
            .find(|s| s.url == "ws://10.0.0.5:45976/ws");
        let added = added.expect("paired source present");
        assert_eq!(added.name, "host-lab-2", "a taken name must not be reused");
        assert_eq!(
            added.scope,
            client::Scope::ReadOnly,
            "the /pair scope is stored with the source"
        );
        assert_eq!(
            store::load_token_for("host-lab-2").0.as_deref(),
            Some(token.as_str())
        );
        assert!(!app.pair_msg.clone().unwrap_or_default().contains(&token));
        assert!(
            app.pair_msg
                .clone()
                .unwrap_or_default()
                .contains("paired host-lab-2")
        );
        // The existing sources keep their names and tokens.
        assert_eq!(app.cfg.sources[0].name, "host-lab");
        assert!(creds.borrow().iter().any(|(u, _)| u == "host-lab-2"));
        clear_isolated_state(&dir);
    }

    /// Rendered-text evidence for the P3b handoff: every surface this card
    /// adds, printed as the text the frame actually draws. Run explicitly:
    /// cargo test -p ebbtop-gui p3b_render_evidence -- --ignored --nocapture
    #[test]
    #[ignore]
    fn p3b_render_evidence() {
        let scene = |label: &str, mut app: App| {
            let t = joined(&render(&mut app, 960.0, 1000.0));
            println!("=== {label} ===\n{t}\n");
        };
        let mut discovered = wizard_app();
        {
            let ob = discovered.onboard.as_mut().expect("wizard open");
            ob.discovery.agents = vec![
                agent("host-lab", "0.2.8", "10.0.0.164", 45976),
                agent("pi", "0.2.8", "10.0.0.22", 45976),
            ];
            ob.discovery.finished = true;
        }
        scene("wizard: discovered agents", discovered);

        let mut empty = wizard_app();
        empty.onboard.as_mut().unwrap().discovery.finished = true;
        scene("wizard: scan finished, nothing answered", empty);

        let mut manual = wizard_app();
        manual.onboard.as_mut().unwrap().name = "myserver".into();
        manual.onboard.as_mut().unwrap().url = "myserver".into();
        scene("wizard: manual path (no discovery)", manual);

        let mut code = wizard_app();
        code.onboard.as_mut().unwrap().pair =
            Some(Pairing::for_address("host-lab", "ws://10.0.0.164/ws"));
        scene("wizard: pairing-code step", code);

        for (label, err) in [
            (
                "refusal: no pending code",
                PairError::from_status(404, "no pending pairing code"),
            ),
            (
                "refusal: invalid code",
                PairError::from_status(403, "invalid pairing code"),
            ),
            (
                "refusal: expired code",
                PairError::from_status(403, "pairing code expired"),
            ),
            (
                "refusal: locked out",
                PairError::from_status(429, "too many attempts; run ebbtop-agent --pair again"),
            ),
            (
                "refusal: bad request",
                PairError::from_status(400, "bad pair request"),
            ),
            (
                "refusal: unreachable",
                PairError::from_transport(
                    "error sending request: Connection refused (os error 111)",
                ),
            ),
            (
                "refusal: timeout",
                PairError::from_transport("error sending request: operation timed out"),
            ),
            (
                "refusal: not the agent",
                PairError::from_transport("HTTP format error: invalid status"),
            ),
        ] {
            let mut app = wizard_app();
            let mut p = Pairing::for_address("host-lab", "ws://10.0.0.164/ws");
            p.error = Some(err);
            app.onboard.as_mut().unwrap().pair = Some(p);
            scene(label, app);
        }

        let (creds, dir) = isolated_state("evidence");
        let mut paired = wizard_app();
        paired.onboard_paired(
            "host-lab",
            "ws://10.0.0.164:45976/ws",
            PairOutcome {
                token: issued_token(),
                host: "host-lab".into(),
                agent_version: "0.2.8".into(),
                scope: "read_only".into(),
            },
        );
        scene("wizard: paired, Save still locked until Test", paired);
        let stored = store::load_token_for("host-lab").0;
        println!(
            "=== credential store ===\nentry present for host-lab: {}\nentry shape: {} chars\n\n",
            stored.is_some(),
            stored.map(|s| s.chars().count()).unwrap_or(0)
        );
        let _ = creds;

        let mut settings = App::with(two_source_cfg(), Some("t".into()), TokenSource::Env, None);
        settings.settings_open = true;
        settings.settings_tab = SettingsTab::Sources;
        settings.pair_discovery.agents = vec![agent("host-lab", "0.2.8", "10.0.0.164", 45976)];
        settings.pair_discovery.finished = true;
        settings.pair_new = Some(Pairing::for_address("host-lab", "ws://10.0.0.164/ws"));
        scene("settings: pair a new host", settings);
        clear_isolated_state(&dir);
    }
}
