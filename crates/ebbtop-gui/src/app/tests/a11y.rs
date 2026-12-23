//! Headless accessibility audit: AccessKit tree, keyboard operability, focus
//! indication and text scaling.
//!
//! Every test renders the real `App` through `ctx.run_ui` with egui's AccessKit
//! generation switched on, so the assertions run against the tree a platform
//! adapter (Windows UIA on the Store build) would actually receive. No test
//! drives a pointer: this is what a keyboard and a screen reader get.
//!
//! Findings, severities and the commands behind each claim:
//! `docs/accessibility-audit.md`. Some tests pin an open gap on purpose (they
//! name it in their doc comment); the fixing slice flips them, it does not
//! relax them.

use super::l10n::{pane_texts, window_rect};
use super::*;

use crate::l10n;

use egui::accesskit::{Action, NodeId, TreeUpdate};

/// One node of the AccessKit tree, flattened for assertions.
///
/// `pub(super)` so the localization tests in the sibling `l10n` module can make
/// the same assertions against a Chinese frame.
#[derive(Clone, Debug)]
pub(super) struct NodeInfo {
    /// AccessKit id, so a test can drive the same `Action::Focus` request a
    /// screen reader issues instead of walking the whole tab order.
    pub(super) id: NodeId,
    pub(super) role: egui::Role,
    pub(super) label: Option<String>,
    pub(super) language: Option<String>,
    pub(super) value: Option<String>,
    pub(super) description: Option<String>,
    pub(super) placeholder: Option<String>,
    pub(super) disabled: bool,
    pub(super) focused: bool,
    pub(super) click: bool,
    pub(super) focus: bool,
    pub(super) rect: Option<[f32; 4]>,
}

impl NodeInfo {
    /// The name a screen reader announces: `label`, else the text in `value`
    /// (egui reports `Role::Label` and `Role::TextRun` text there), else the
    /// description. A placeholder is not a name — see
    /// `named_by_placeholder_only`.
    pub(super) fn name(&self) -> Option<&str> {
        [
            self.label.as_deref(),
            self.value.as_deref(),
            self.description.as_deref(),
        ]
        .into_iter()
        .flatten()
        .find(|s| !s.trim().is_empty())
    }

    pub(super) fn named_by_placeholder_only(&self) -> bool {
        self.name().is_none()
            && self
                .placeholder
                .as_deref()
                .is_some_and(|p| !p.trim().is_empty())
    }

    pub(super) fn role_name(&self) -> String {
        format!("{:?}", self.role)
    }

    /// A `egui_extras` table row: the row `Ui` senses clicks, so it is
    /// focusable, but `TableRow` never reports a role or a name (finding A-2).
    pub(super) fn is_table_row(&self) -> bool {
        self.role == egui::Role::GenericContainer && self.name().is_none()
    }

    /// The drag handle between the top panes and the tables: `Sense::drag()`,
    /// named Splitter role since A-2, keyboard-operable since A-8 (arrow
    /// and Page keys move it).
    pub(super) fn is_splitter(&self) -> bool {
        self.role == egui::Role::Splitter
    }
}

/// What one frame produced.
pub(super) struct Frame {
    pub(super) nodes: Vec<NodeInfo>,
    pub(super) texts: Vec<String>,
    pub(super) shapes: Vec<egui::epaint::ClippedShape>,
}

impl Frame {
    /// Every string the tree exposes.
    pub(super) fn tree_text(&self) -> Vec<String> {
        self.nodes
            .iter()
            .flat_map(|n| [n.label.clone(), n.value.clone(), n.description.clone()])
            .flatten()
            .collect()
    }

    pub(super) fn focus(&self) -> Option<&NodeInfo> {
        self.nodes.iter().find(|n| n.focused)
    }

    pub(super) fn by_name(&self, name: &str) -> Option<&NodeInfo> {
        self.nodes.iter().find(|n| n.name() == Some(name))
    }

    /// Inputs a screen reader must be able to name, that have no name at all
    /// (a hint text is tracked separately by `named_by_placeholder_only`).
    pub(super) fn nameless_inputs(&self) -> Vec<&NodeInfo> {
        self.nodes
            .iter()
            .filter(|n| egui::accessibility::is_input(n.role))
            .filter(|n| n.name().is_none() && !n.named_by_placeholder_only())
            .collect()
    }

    /// Focusable controls a reader reaches with Tab. Table rows and the
    /// splitter are excluded here: both are named since A-2, and their
    /// generated names are censused by the tab-order test instead.
    pub(super) fn unnamed_focusables(&self) -> Vec<&NodeInfo> {
        self.nodes
            .iter()
            .filter(|n| n.focus || n.click)
            .filter(|n| n.name().is_none())
            .filter(|n| !n.is_table_row() && !n.is_splitter())
            // egui's scrollbars carry the ScrollBar role and no label; UIA
            // announces the role, and WCAG asks for a name on controls whose
            // purpose the role alone does not convey.
            .filter(|n| n.role != egui::Role::ScrollBar)
            .collect()
    }

    /// Painted text that survives its clip rect (what the user can see).
    pub(super) fn visible_texts(&self) -> Vec<(egui::Rect, String)> {
        let mut out = vec![];
        for c in &self.shapes {
            if let egui::Shape::Text(t) = &c.shape {
                let text = t.galley.text().trim().to_string();
                if text.is_empty() {
                    continue;
                }
                let vis = t.visual_bounding_rect().intersect(c.clip_rect);
                if vis.width() > 0.5 && vis.height() > 0.5 {
                    out.push((vis, text));
                }
            }
        }
        out
    }

    /// Visible text runs in paint order, each with the index of its shape. Used
    /// by the localization walk to keep a check on one layer: the Settings
    /// window paints an opaque background over the dashboard, so only the runs
    /// painted after that background belong to the pane.
    pub(super) fn visible_texts_indexed(&self) -> Vec<(usize, egui::Rect, String)> {
        let mut out = vec![];
        for (i, c) in self.shapes.iter().enumerate() {
            if let egui::Shape::Text(t) = &c.shape {
                let text = t.galley.text().trim().to_string();
                if text.is_empty() {
                    continue;
                }
                let vis = t.visual_bounding_rect().intersect(c.clip_rect);
                if vis.width() > 0.5 && vis.height() > 0.5 {
                    out.push((i, vis, text));
                }
            }
        }
        out
    }

    /// Per-shape census of painted text: how many runs survive their clip rect
    /// and how many are painted entirely outside it. This is the evidence for
    /// the report's zoom table (A-5); the numbers are pinned in
    /// `a11y_zoom_paints_no_overlapping_text_and_keeps_panes_reachable`.
    pub(super) fn text_census(&self) -> (usize, usize) {
        let mut visible = 0;
        let mut clipped = 0;
        for c in &self.shapes {
            if let egui::Shape::Text(t) = &c.shape {
                if t.galley.text().trim().is_empty() {
                    continue;
                }
                let vis = t.visual_bounding_rect().intersect(c.clip_rect);
                if vis.width() > 0.5 && vis.height() > 0.5 {
                    visible += 1;
                } else {
                    clipped += 1;
                }
            }
        }
        (visible, clipped)
    }

    /// Visible text runs that overlap another visible run.
    pub(super) fn visible_text_overlaps(&self) -> Vec<String> {
        let texts = self.visible_texts();
        let mut out = vec![];
        for i in 0..texts.len() {
            for j in i + 1..texts.len() {
                let hit = texts[i].0.intersect(texts[j].0);
                if hit.width() > 1.0 && hit.height() > 1.0 {
                    out.push(format!("{:?} x {:?}", texts[i].1, texts[j].1));
                }
            }
        }
        out
    }
}

/// A persistent headless context with AccessKit on, so focus, scroll offsets
/// and the tree survive between frames like they do in a running app.
pub(super) struct Walk {
    pub(super) ctx: egui::Context,
}

impl Walk {
    pub(super) fn new() -> Self {
        Self::at_zoom(1.0)
    }

    pub(super) fn at_zoom(zoom: f32) -> Self {
        let ctx = egui::Context::default();
        style(&ctx);
        ctx.enable_accesskit();
        ctx.set_zoom_factor(zoom);
        Self { ctx }
    }

    /// One frame. `screen` is the physical window size; the points handed to
    /// egui shrink as the zoom factor grows, exactly like a real window.
    pub(super) fn frame(
        &mut self,
        app: &mut App,
        screen: (f32, f32),
        events: Vec<egui::Event>,
    ) -> Frame {
        self.frame_age(app, screen, events, Some(0))
    }

    pub(super) fn frame_age(
        &mut self,
        app: &mut App,
        screen: (f32, f32),
        events: Vec<egui::Event>,
        age_ms: Option<u64>,
    ) -> Frame {
        let zoom = self.ctx.zoom_factor();
        if let Some(age) = age_ms {
            let shared = app.shared();
            let mut s = shared.lock().unwrap();
            if s.last_new_sample_recv_ms != 0 {
                s.last_new_sample_recv_ms = client::now_ms().saturating_sub(age);
            }
        }
        let points = egui::vec2(screen.0 / zoom, screen.1 / zoom);
        let mut input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, points)),
            focused: true,
            ..Default::default()
        };
        input.events = events;
        let mut out = self.ctx.run_ui(input, |ui| app.draw(ui));
        out.textures_delta.clear(); // no renderer in tests
        let update = out
            .platform_output
            .accesskit_update
            .clone()
            .unwrap_or(TreeUpdate {
                nodes: vec![],
                tree: None,
                tree_id: egui::accesskit::TreeId::ROOT,
                focus: NodeId(0),
            });
        Frame {
            nodes: nodes_of(&update),
            texts: texts(&out.shapes),
            shapes: out.shapes,
        }
    }

    /// Three settled frames, like the existing render helpers.
    pub(super) fn settle(&mut self, app: &mut App, screen: (f32, f32)) -> Frame {
        let mut last = self.frame(app, screen, vec![]);
        for _ in 0..2 {
            last = self.frame(app, screen, vec![]);
        }
        last
    }

    pub(super) fn tab(&mut self, app: &mut App, screen: (f32, f32)) -> Frame {
        self.frame(app, screen, vec![key(egui::Key::Tab)])
    }

    /// Tab until the focused node matches `want`. Returns the stop index and
    /// the frame of the *following* frame, because egui paints focus one frame
    /// after the key press (the tree already reports it in the press frame).
    pub(super) fn focus_matching(
        &mut self,
        app: &mut App,
        screen: (f32, f32),
        max: usize,
        want: impl Fn(&NodeInfo) -> bool,
    ) -> Option<(usize, Frame)> {
        for i in 0..max {
            let f = self.tab(app, screen);
            if f.focus().is_some_and(&want) {
                let settled = self.frame(app, screen, vec![]);
                return Some((i, settled));
            }
        }
        None
    }
}

fn nodes_of(update: &TreeUpdate) -> Vec<NodeInfo> {
    update
        .nodes
        .iter()
        .map(|(id, node)| NodeInfo {
            id: *id,
            role: node.role(),
            label: node.label().map(str::to_string),
            language: node.language().map(|s| s.to_string()),
            value: node.value().map(str::to_string),
            description: node.description().map(str::to_string),
            placeholder: node.placeholder().map(str::to_string),
            disabled: node.is_disabled(),
            focused: *id == update.focus,
            click: node.supports_action(Action::Click),
            focus: node.supports_action(Action::Focus),
            rect: node
                .bounds()
                .map(|b| [b.x0 as f32, b.y0 as f32, b.x1 as f32, b.y1 as f32]),
        })
        .collect()
}

fn key(k: egui::Key) -> egui::Event {
    egui::Event::Key {
        key: k,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: Default::default(),
    }
}

fn shift_tab() -> egui::Event {
    egui::Event::Key {
        key: egui::Key::Tab,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: egui::Modifiers::SHIFT,
    }
}

fn text(s: &str) -> egui::Event {
    egui::Event::Text(s.to_string())
}

fn to_rect(r: [f32; 4]) -> egui::Rect {
    egui::Rect::from_min_max(egui::pos2(r[0], r[1]), egui::pos2(r[2], r[3]))
}

/// Painted primitives inside `rect`, as text, so two frames can be diffed.
fn paint_in(shapes: &[egui::epaint::ClippedShape], rect: egui::Rect) -> Vec<String> {
    fn walk(s: &egui::Shape, rect: egui::Rect, out: &mut Vec<String>) {
        match s {
            egui::Shape::Rect(r) if rect.intersects(r.rect) => {
                out.push(format!("rect fill={:?} stroke={:?}", r.fill, r.stroke))
            }
            egui::Shape::LineSegment { points, stroke }
                if points.iter().any(|p| rect.contains(*p)) =>
            {
                out.push(format!("line stroke={stroke:?}"))
            }
            egui::Shape::Text(t) if rect.intersects(t.visual_bounding_rect()) => out.push(format!(
                "text {:?} color={:?}",
                t.galley.text(),
                t.override_text_color.or(Some(t.fallback_color))
            )),
            egui::Shape::Vec(v) => v.iter().for_each(|x| walk(x, rect, out)),
            _ => {}
        }
    }
    let mut out = vec![];
    shapes.iter().for_each(|c| walk(&c.shape, rect, &mut out));
    out
}

/// Dashboard with the fixture sample: 401 processes, a hottest pid with detail
/// history, one disk. `onboard` cleared so the wizard does not cover it.
pub(super) fn dashboard() -> App {
    let mut app = App::with(Config::default(), Some("t".into()), TokenSource::Env, None);
    app.onboard = None;
    fake_state(&app, client::now_ms());
    // The scenes here are the UI a user meets on a current host, so the
    // fixture's agent version is moved past the releases that added the
    // IO rate fields (0.5.0) and the per-process GPU samples (0.6.0,
    // issue #143): the dashboard keeps both IO columns and both GPU
    // columns, which is what the audit's censuses count. Only the string
    // changes, so the rest of the fixture (host, memory, temperature)
    // stays byte-identical to the version-chip tests that assert on
    // `fake_state`'s agent version.
    {
        let shared = app.shared();
        let mut s = shared.lock().unwrap();
        if let Some(m) = s.metrics.as_mut() {
            m.agent_version = Some("0.6.0".into());
        }
    }
    app
}

/// Every screen the card names, in the state a user meets it.
fn screens() -> Vec<(&'static str, App)> {
    let mut out: Vec<(&'static str, App)> = vec![];

    out.push(("dashboard", dashboard()));

    let mut sel = dashboard();
    sel.selected = Some(4242);
    out.push(("dashboard + detail", sel));

    let mut wiz = App::with(Config::default(), None, TokenSource::Missing, None);
    wiz.onboard = Some(Onboard::default());
    out.push(("onboarding", wiz));

    let mut paired = App::with(Config::default(), None, TokenSource::Missing, None);
    paired.onboard = Some(Onboard {
        name: "lab".into(),
        url: "127.0.0.1:1".into(),
        pair: Some(Pairing::for_address("lab", "127.0.0.1:1")),
        ..Onboard::default()
    });
    out.push(("onboarding + pairing code", paired));

    let tabs: Vec<(&str, SettingsTab)> = {
        let mut v = vec![
            ("settings sources", SettingsTab::Sources),
            ("settings display", SettingsTab::Display),
            ("settings theme", SettingsTab::Theme),
            ("settings connection", SettingsTab::Connection),
        ];
        // The Updates tab exists only in updater builds: the Store package
        // compiles the updater out, and SettingsTab::Updates is cfg-gated in
        // app.rs, so this scene is absent from store-feature test runs.
        #[cfg(not(feature = "store"))]
        v.push(("settings updates", SettingsTab::Updates));
        v
    };
    for (name, tab) in tabs {
        let mut app = App::with(Config::default(), Some("t".into()), TokenSource::Env, None);
        app.onboard = None;
        app.settings_open = true;
        app.settings_tab = tab;
        out.push((name, app));
    }

    let mut kill = dashboard();
    kill.selected = Some(4242);
    kill.kill_confirm = Some(KillConfirm {
        pid: 4242,
        name: "hottest-proc".into(),
        start_time_ms: 1,
    });
    out.push(("kill confirm", kill));

    // The update dialog is an updater-build scene: the App::update field it
    // drives is cfg-gated out of store builds.
    #[cfg(not(feature = "store"))]
    {
        let mut upd = App::with(Config::default(), Some("t".into()), TokenSource::Env, None);
        upd.onboard = None;
        upd.update.start(|| Ok(r#"{"tag_name": "v99.7.0"}"#.into()));
        settle_update(&mut upd);
        out.push(("update dialog", upd));
    }

    out
}

// ---------------------------------------------------------------- tests ---

/// Invariant: every screen builds a tree, and every control a reader reaches
/// has an accessible name. Table rows and the splitter (named since A-2)
/// are asserted separately by
/// `a11y_table_rows_and_splitter_have_role_and_name`.
#[test]
fn a11y_every_screen_exposes_named_controls() {
    let mut w = Walk::new();
    for (name, mut app) in screens() {
        let f = w.settle(&mut app, (960.0, 1000.0));
        assert!(!f.nodes.is_empty(), "{name}: empty accessibility tree");
        assert!(
            f.nodes.iter().any(|n| n.name().is_some()),
            "{name}: no named node at all"
        );
        let nameless: Vec<String> = f
            .nameless_inputs()
            .iter()
            .map(|n| {
                format!(
                    "{} rect={:?} placeholder={:?}",
                    n.role_name(),
                    n.rect,
                    n.placeholder
                )
            })
            .collect();
        assert!(
            nameless.is_empty(),
            "{name}: input without an accessible name: {nameless:?}"
        );
        let unnamed: Vec<String> = f
            .unnamed_focusables()
            .iter()
            .map(|n| n.role_name())
            .collect();
        assert!(
            unnamed.is_empty(),
            "{name}: focusable control without a name: {unnamed:?}"
        );
    }
}

/// The Theme pane is a Settings surface with new controls: every shipped theme
/// must be reachable by name, the folder/reload/write controls must be present,
/// and the pane must fit the 620 pt content width at the minimum window
/// (480x420) and at 200% zoom — no overlapping or missing text.
#[test]
fn a11y_theme_pane_lists_every_theme_and_fits_the_minimum_window() {
    let themes = ["Dark", "Light", "High contrast"];
    for (name, zoom, screen) in [
        ("480x420", 1.0f32, (480.0f32, 420.0f32)),
        ("480x420 @200%", 2.0, (480.0, 420.0)),
        ("960x1000", 1.0, (960.0, 1000.0)),
    ] {
        let mut w = Walk::at_zoom(zoom);
        let mut app = App::with(Config::default(), Some("t".into()), TokenSource::Env, None);
        app.onboard = None;
        app.settings_open = true;
        app.settings_tab = SettingsTab::Theme;
        let f = w.settle(&mut app, screen);
        for t in themes {
            assert!(
                f.by_name(t).is_some(),
                "{name}: theme row {t:?} is not reachable in the tree"
            );
        }
        for b in ["Open theme folder", "Reload"] {
            assert!(f.by_name(b).is_some(), "{name}: {b:?} button missing");
        }
        // Every control the pane draws sits inside the window: a row or button
        // pushed past the edge is the layout failure this pins.
        let points = egui::vec2(screen.0 / zoom, screen.1 / zoom);
        let mut rects = vec![];
        for t in themes.iter().chain(["Open theme folder", "Reload"].iter()) {
            let r = f
                .by_name(t)
                .and_then(|n| n.rect)
                .unwrap_or_else(|| panic!("{name}: {t:?} has no bounds"));
            assert!(
                r[0] >= -0.5 && r[2] <= points.x + 0.5,
                "{name}: {t:?} is drawn outside the window ([{:.0}, {:.0}] of {:.0} pt)",
                r[0],
                r[2],
                points.x
            );
            rects.push(r);
        }
        // The pane never demands more width than its 620 pt content limit (the
        // rows are what a long theme name would widen).
        let left = rects.iter().fold(f32::MAX, |m, r| m.min(r[0]));
        let right = rects.iter().fold(0.0f32, |m, r| m.max(r[2]));
        assert!(
            right - left <= 640.0,
            "{name}: the pane's controls span {:.0} pt, past the 620 pt limit",
            right - left
        );
    }
}

/// Finding A-2 (resolved): `egui_extras` table rows and the drag handle
/// carry role, name and bounds. Every Row node in the tree is named and
/// located, no anonymous GenericContainer row remains, the splitter is a
/// named Splitter, and the tab walk no longer strands unnamed row stops.
#[test]
fn a11y_table_rows_and_splitter_have_role_and_name() {
    let mut w = Walk::new();
    let mut app = dashboard();
    let f = w.settle(&mut app, (960.0, 1000.0));
    let rows: Vec<_> = f
        .nodes
        .iter()
        .filter(|n| n.role == egui::Role::Row)
        .collect();
    assert!(
        rows.len() > 1,
        "expected rows from both tables, got {}",
        rows.len()
    );
    for n in &rows {
        assert!(
            n.name().is_some_and(|s| !s.trim().is_empty()),
            "table row without a name: {n:?}"
        );
        let r = n.rect.expect("table row without bounds");
        assert!(
            r[0].is_finite() && r[1].is_finite() && r[2] > r[0] && r[3] > r[1],
            "table row bounds are empty: {r:?}"
        );
    }
    // Row Uis themselves stay in the tree as unnamed GenericContainers
    // (layout grouping), but with CLICK sense they are not focusable:
    // Tab lands on the named first cell, whose node carries the Row role.
    let focusable_unnamed = f
        .nodes
        .iter()
        .filter(|n| n.is_table_row() && n.focus)
        .count();
    assert_eq!(
        focusable_unnamed, 0,
        "focusable anonymous table rows remain"
    );
    let splitters: Vec<_> = f
        .nodes
        .iter()
        .filter(|n| n.role == egui::Role::Splitter)
        .collect();
    assert_eq!(splitters.len(), 1, "expected exactly one named splitter");
    assert!(
        splitters[0].name().is_some_and(|s| !s.trim().is_empty()),
        "splitter without a name"
    );
    let r = splitters[0].rect.expect("splitter without bounds");
    assert!(
        r[2] > r[0] && r[3] > r[1],
        "splitter bounds are empty: {r:?}"
    );

    // The rows are what Tab walks through: no stop may be an unnamed row.
    let mut w = Walk::new();
    let mut app = dashboard();
    w.settle(&mut app, (960.0, 1000.0));
    let mut unnamed_stops = 0;
    for _ in 0..400 {
        let f = w.tab(&mut app, (960.0, 1000.0));
        // The Window node itself is unnamed at wrap points; it is the
        // viewport, not a control (same exemption as scrollbars above).
        if f.focus()
            .is_some_and(|n| n.name().is_none() && n.role != egui::Role::Window)
        {
            unnamed_stops += 1;
        }
    }
    assert_eq!(
        unnamed_stops, 0,
        "tab walk still strands {unnamed_stops} unnamed stops in 400 tabs"
    );
}

/// The named first cell is the keyboard target (A-2): tabbing to a
/// process row and pressing Space selects it, exactly as a click does.
#[test]
fn a11y_space_on_a_focused_process_row_selects_it() {
    let mut w = Walk::new();
    let mut app = dashboard();
    let (_, f) = w
        .focus_matching(&mut app, (960.0, 1000.0), 400, |n| {
            n.role == egui::Role::Row && n.name().is_some_and(|s| s.contains("(PID "))
        })
        .expect("a process row must be Tab-reachable");
    let name = f
        .focus()
        .and_then(|n| n.name())
        .expect("focused row without a name")
        .to_string();
    let pid = name
        .split("(PID ")
        .nth(1)
        .and_then(|rest| rest.split(')').next())
        .expect("row name without a PID")
        .trim()
        .parse()
        .expect("row PID does not parse");
    w.frame(&mut app, (960.0, 1000.0), vec![key(egui::Key::Space)]);
    w.frame(&mut app, (960.0, 1000.0), vec![]);
    assert_eq!(
        app.selected,
        Some(pid),
        "Space on a focused process row must select it (row {name:?})"
    );
}

/// Finding A-1 (resolved): `w::meter` and `w::cpu_bar_cell` paint their label
/// and value with `painter.galley`, and each painted widget attaches a
/// named Label node carrying the same words (`paint_accesskit_label` in
/// widgets.rs). Every painted string in the dashboard fixture must be
/// present in the tree; a new painted-only string fails here by name.
#[test]
fn a11y_painted_metrics_are_in_the_tree() {
    let mut w = Walk::new();
    let mut app = dashboard();
    let f = w.settle(&mut app, (960.0, 1000.0));
    let tree = f.tree_text();
    let placeholders: Vec<&str> = f
        .nodes
        .iter()
        .filter_map(|n| n.placeholder.as_deref())
        .collect();
    let mut missing: Vec<String> = f
        .texts
        .iter()
        .map(|t| t.trim().to_string())
        .filter(|t| !t.is_empty())
        .filter(|t| !tree.iter().any(|s| s.contains(t)))
        .filter(|t| !placeholders.iter().any(|p| p.contains(t.as_str())))
        .collect();
    missing.sort();
    missing.dedup();

    assert!(
        missing.is_empty(),
        "painted strings are missing from the accessibility tree (A-1): {missing:?}"
    );

    // Everything else that is painted is exposed: the words a sighted user
    // reads are the words the tree carries.
    for expected in [
        "LIVE",
        "PID",
        "Name",
        "CPU%",
        "MEM%",
        "401 of 401",
        "v proc",
        "v workloads",
    ] {
        assert!(
            tree.iter().any(|s| s.contains(expected)),
            "{expected:?} is painted but not exposed: {tree:?}"
        );
    }
}

/// Invariant (passes): the keyboard alone selects a process, reaches the Kill
/// action and confirms it. This is the walkthrough behind the Store
/// statement's keyboard claim: ArrowDown selects, Tab reaches Kill in 14
/// presses, Space opens the dialog, Space on "Send TERM" runs the kill path.
/// (#137 added the top-bar Spikes control before Settings, one stop earlier.)
#[test]
fn a11y_keyboard_selects_a_row_and_reaches_kill() {
    const SCREEN: (f32, f32) = (960.0, 1000.0);
    let mut w = Walk::new();
    let mut app = dashboard();
    w.settle(&mut app, SCREEN);

    // Arrow keys select in the visible (filtered, sorted) order.
    let f = w.frame(&mut app, SCREEN, vec![key(egui::Key::ArrowDown)]);
    assert_eq!(
        app.selected,
        Some(4242),
        "ArrowDown must select the first row"
    );
    assert!(
        !f.texts.iter().any(|t| t == "v proc-detail"),
        "the detail pane is drawn before the table, so it appears on the next frame"
    );
    w.frame(&mut app, SCREEN, vec![]);

    // Tab reaches the Kill button without a pointer.
    let (stop, _) = w
        .focus_matching(&mut app, SCREEN, 40, |n| n.name() == Some("Kill"))
        .expect("Kill must be reachable with Tab");
    assert_eq!(
        stop, 21,
        "documented tab order changed: Kill is stop 22 (index 21): the Spikes \
         control (#137) added one earlier stop, the module system adds eight \
         (eight module action menus and the Add control, process zone included) \
         above the tables, and the detail module's own Actions menu sits \
         immediately before Kill"
    );

    // Space activates the focused button and opens the confirm dialog.
    let _ = w.frame(&mut app, SCREEN, vec![key(egui::Key::Space)]);
    assert_eq!(
        app.kill_confirm.as_ref().map(|k| k.pid),
        Some(4242),
        "Space on Kill must open the confirm"
    );
    let f = w.frame(&mut app, SCREEN, vec![]);
    assert!(
        f.texts.iter().any(|t| t.contains("Kill process")),
        "confirm dialog did not render"
    );
    assert!(
        f.texts
            .iter()
            .any(|t| t.contains("Send SIGTERM to \"hottest-proc\" (pid 4242)")),
        "confirm dialog must name the process and pid"
    );

    // Tab into the dialog, choose TERM, and confirm. Finding A-3 (fixed): egui
    // does not move focus into a window on its own, so the confirm used to sit
    // behind every visible table row in the tab order — 84 presses from Kill
    // (the header's Pin button adds one named stop when a row is selected, and
    // the six sortable headers — five in the workloads pane plus the process
    // table's Workload column — add six more). The dialog now focuses its own
    // default action on the frame it opens, so the confirm is the first stop.
    let f = w.frame(&mut app, SCREEN, vec![]);
    assert_eq!(
        f.focus().and_then(|n| n.name()).map(str::to_string),
        Some("Send TERM".to_string()),
        "the confirm must focus its default action when it opens (A-3)"
    );
    // One Tab must move to the next control *inside* the dialog. Before the fix
    // this press landed on the first table row behind it.
    let f = w.tab(&mut app, SCREEN);
    assert_eq!(
        f.focus().and_then(|n| n.name()).map(str::to_string),
        Some("Send INT".to_string()),
        "one Tab from the default action must reach the next dialog control"
    );
    // Focus must stay where the user put it: a dialog that re-took focus every
    // frame would trap Tab on the first button and make INT/Cancel unreachable.
    let _ = w.frame(&mut app, SCREEN, vec![shift_tab()]);
    let f = w.frame(&mut app, SCREEN, vec![]);
    assert_eq!(
        f.focus().and_then(|n| n.name()).map(str::to_string),
        Some("Send TERM".to_string()),
        "Shift+Tab must return to Send TERM and focus must not be re-grabbed"
    );
    let f = w.tab(&mut app, SCREEN);
    assert_eq!(
        f.focus().and_then(|n| n.name()).map(str::to_string),
        Some("Send INT".to_string()),
        "focus must still move freely after the opening frame"
    );
    w.frame(&mut app, SCREEN, vec![shift_tab()]);
    let _ = w.frame(&mut app, SCREEN, vec![]);
    w.frame(&mut app, SCREEN, vec![key(egui::Key::Space)]);
    assert!(
        app.kill_confirm.is_none(),
        "confirming must close the dialog"
    );
    let note = app.kill_note.clone().unwrap_or_default();
    assert!(
        note.starts_with("kill sent: pid 4242") || note.starts_with("kill unavailable"),
        "Space on Send TERM must run the kill path, got {note:?}"
    );
}

/// Issue #42: the Workloads sort headers are controls, not decoration. Each is
/// a named, click-sensing node in the AccessKit tree, so a screen reader
/// announces it and UIA can invoke it; Tab reaches them as well, which is the
/// keyboard path beside the pointer one proved by
/// `workload_headers_sort_the_pane_and_leave_the_filter_alone`.
#[test]
fn a11y_workload_sort_headers_are_named_and_tab_reachable() {
    const SCREEN: (f32, f32) = (960.0, 1000.0);
    let mut w = Walk::new();
    let mut app = dashboard();
    let f = w.settle(&mut app, SCREEN);
    // The fixture sorts memory-first, so those two headers carry the glyph.
    // The text of a Label is also emitted as a child TextRun node, so pick the
    // control (the node that reports the Click action), not the run.
    for name in ["Workload", "PIDs", "CPU%", "RSS%▼", "RSS▼"] {
        let node = f
            .nodes
            .iter()
            .find(|n| n.name() == Some(name) && n.click)
            .unwrap_or_else(|| panic!("no clickable {name:?} header: {:?}", f.tree_text()));
        assert_eq!(
            node.role,
            egui::Role::Label,
            "the {name:?} header must be a Label control"
        );
    }

    let mut stops: Vec<String> = vec![];
    for _ in 0..80 {
        let g = w.tab(&mut app, SCREEN);
        if let Some(name) = g.focus().and_then(NodeInfo::name) {
            stops.push(name.to_string());
        }
    }
    for want in ["Workload", "PIDs", "CPU%", "RSS%▼", "RSS▼"] {
        assert!(
            stops.iter().any(|s| s == want),
            "Tab never landed on the {want:?} header: {stops:?}"
        );
    }
}

/// Issue #42 (keyboard half): Space on a focused Workloads sort header sorts
/// the pane, so the pointer path proved in
/// `workload_headers_sort_the_pane_and_leave_the_filter_alone` is not the only
/// way in. Before this slice the headers were plain labels with no stop at all.
#[test]
fn a11y_space_on_a_focused_workload_header_sorts_the_pane() {
    const SCREEN: (f32, f32) = (960.0, 1000.0);
    let mut w = Walk::new();
    let mut app = dashboard();
    w.settle(&mut app, SCREEN);
    assert_eq!(
        wl_sort_preset(&module_of(&app.cfg, store::ModuleKind::Workloads)),
        (view::WorkloadSortKey::Mem, true)
    );

    let (_, f) = w
        .focus_matching(&mut app, SCREEN, 40, |n| {
            n.name() == Some("Workload") && n.click
        })
        .expect("the Workload header must be Tab-reachable");
    assert!(f.focus().is_some_and(|n| n.name() == Some("Workload")));
    w.frame(&mut app, SCREEN, vec![key(egui::Key::Space)]);
    let after = w.frame(&mut app, SCREEN, vec![]);
    assert_eq!(
        wl_sort_preset(&module_of(&app.cfg, store::ModuleKind::Workloads)),
        (view::WorkloadSortKey::Name, false),
        "Space must sort by the name, A-Z"
    );
    assert!(
        after.tree_text().iter().any(|t| t == "Workload▲"),
        "the header must show the direction glyph after a keyboard sort"
    );
}

/// Invariant (passes): the tab order starts at the status bar, visits every
/// pane title once, and wraps — no keyboard trap.
///
/// This test also owns the tab census behind finding A-2: of 400 presses,
/// 7 land on anonymous nodes, all of them the egui Window node itself at
/// wrap points, and none are table rows (resolved: rows are named stops
/// on their first cells). The default cycle is 54 stops (wrap at press 54)
/// with one anonymous Window stop per cycle; the counts are pinned exactly,
/// so a change in the row/tab model must update the finding, not widen it.
/// The two GPU% / VRAM headers (issue #143) added two named stops to the
/// 52-stop cycle of the previous candidate (wrap at press 52, 7 unnamed).
#[test]
fn a11y_tab_order_starts_in_the_status_bar_and_wraps() {
    const SCREEN: (f32, f32) = (960.0, 1000.0);
    let mut w = Walk::new();
    let mut app = dashboard();
    w.settle(&mut app, SCREEN);
    let mut stops: Vec<String> = vec![];
    let mut wrap_at = None;
    let mut unnamed_stops = 0usize;
    let mut row_stops = 0usize;
    for i in 0..400 {
        let f = w.tab(&mut app, SCREEN);
        let what = f
            .focus()
            .map(|n| format!("{} {:?}", n.role_name(), n.name()))
            .unwrap_or_else(|| "NONE".into());
        if f.focus().is_some_and(|n| n.name().is_none()) {
            unnamed_stops += 1;
        }
        if f.focus().is_some_and(NodeInfo::is_table_row) {
            row_stops += 1;
        }
        if i > 0 && wrap_at.is_none() && what == stops[0] {
            wrap_at = Some(i);
        }
        stops.push(what);
    }
    let wrap_at = wrap_at.unwrap_or_else(|| {
        panic!(
            "Tab never wrapped inside 400 presses ({} stops): focus order may be trapped",
            stops.len()
        )
    });
    assert_eq!(stops[0], "Button Some(\"Settings\")", "first stop changed");
    assert_eq!(
        stops[wrap_at], stops[0],
        "the wrap must return to the first stop"
    );
    eprintln!(
        "tab census: {unnamed_stops}/400 unnamed stops, {row_stops} of them table rows (wrap at press {wrap_at})"
    );
    // Re-derived on this candidate (issue #143): 54-stop cycle (wrap at
    // press 54) with one anonymous Window stop per cycle, so 400 presses
    // land on 7 unnamed stops (400 / 54 = 7 remainder 22). The previous
    // candidate measured 52 stops (wrap at press 52, 7 unnamed); the
    // resource-zone build before that measured 8 unnamed stops with wrap
    // at press 50 (a 50-stop cycle).
    assert_eq!(
        wrap_at, 54,
        "the tab cycle length moved; update A-2's numbers instead of widening the finding"
    );
    assert_eq!(
        unnamed_stops, 7,
        "the unnamed-stop census moved; update A-2's numbers instead of widening the finding"
    );
    assert_eq!(
        row_stops, 0,
        "the table-row stop census moved; update A-2's numbers instead of widening the finding"
    );
}

/// Invariant: the Settings → Modules pane fits the minimum window and 200%
/// zoom inside the 620 pt content cap, and every control in it is a named stop.
///
/// The pane's body scrolls, so "fits" is measured on the pane's own paint
/// layer: no run of it may stick out of the window, and every input must carry
/// a real name (a placeholder alone is not one).
#[test]
fn a11y_modules_pane_fits_the_minimum_window_and_200_percent_zoom() {
    for (zoom, screen) in [(1.0, (480.0, 420.0)), (2.0, (480.0, 420.0))] {
        let mut w = Walk::at_zoom(zoom);
        let mut app = dashboard();
        app.settings_open = true;
        app.settings_tab = SettingsTab::Modules;
        let f = w.settle(&mut app, screen);
        let loc = app.cfg.locale();
        let pane = window_rect(&f).expect("the Settings window node");
        for (r, text) in pane_texts(&f, pane) {
            assert!(
                r.min.x >= pane.min.x - 1.0 && r.max.x <= pane.max.x + 1.0,
                "zoom {zoom}: {text:?} is painted outside the window: {r:?} vs {pane:?}"
            );
        }
        let joined = f.texts.join("\n");
        // What must be on screen at every zoom: the pane's heading, its layout
        // choice and its two primary actions. The instance rows live below
        // them and scroll inside the pane's cap, which is what the cap is for.
        for key in [
            Key::TabModules,
            Key::PanelsHeader,
            Key::ModuleAdd,
            Key::ModuleReset,
            Key::ModuleLayout,
        ] {
            assert!(
                joined.contains(l10n::text(loc, key)),
                "zoom {zoom}: modules pane lost {key:?}"
            );
        }
        if zoom <= 1.0 {
            for key in [Key::ModuleMoveUp, Key::BtnRemove] {
                assert!(
                    joined.contains(l10n::text(loc, key)),
                    "zoom {zoom}: modules pane lost {key:?}"
                );
            }
            // The list itself starts on screen at the minimum size; its tail
            // scrolls inside the pane's cap.
            assert!(
                joined.contains("1. "),
                "zoom {zoom}: the module list is missing: {joined:.300}"
            );
        }
        for n in f
            .nodes
            .iter()
            .filter(|n| egui::accessibility::is_input(n.role))
        {
            assert!(
                n.name().is_some(),
                "zoom {zoom}: input without a real name: {:?}",
                n.role
            );
        }
    }
}

/// The dashboard modules are operable without a pointer: a module's `Actions`
/// menu is a Tab stop, Space opens it, its three items are named, and a screen
/// reader's click on `Remove` removes that instance.
#[test]
fn a11y_module_actions_are_keyboard_operable() {
    const SCREEN: (f32, f32) = (960.0, 1000.0);
    let mut w = Walk::new();
    let mut app = dashboard();
    w.settle(&mut app, SCREEN);
    let before: Vec<u64> = app.cfg.module_list().iter().map(|m| m.id).collect();
    let (stop, f) = w
        .focus_matching(&mut app, SCREEN, 40, |n| n.name() == Some("Actions"))
        .expect("a module's actions menu must be a Tab stop");
    assert!(
        stop < 20,
        "the zone's stops come before the tables (Kill is 20): {stop}"
    );
    let _ = f;
    // Space activates the focused button, which opens the menu.
    w.frame(&mut app, SCREEN, vec![key(egui::Key::Space)]);
    let f = w.frame(&mut app, SCREEN, vec![]);
    for item in ["Move up", "Move down", "Remove"] {
        assert!(
            f.by_name(item).is_some(),
            "{item} must be in the open menu: {:?}",
            f.tree_text()
        );
    }
    // What a screen reader issues: activate the item by its node.
    let remove = f.by_name("Remove").expect("the Remove item").id;
    w.frame(
        &mut app,
        SCREEN,
        vec![egui::Event::AccessKitActionRequest(
            egui::accesskit::ActionRequest {
                action: Action::Click,
                target_tree: egui::accesskit::TreeId::ROOT,
                target_node: remove,
                data: None,
            },
        )],
    );
    let _ = w.frame(&mut app, SCREEN, vec![]);
    let after: Vec<u64> = app.cfg.module_list().iter().map(|m| m.id).collect();
    assert_eq!(
        after.len(),
        before.len() - 1,
        "activating Remove removes exactly one instance: {before:?} -> {after:?}"
    );
    assert!(
        before.iter().filter(|id| !after.contains(id)).count() == 1,
        "the removed instance is the one whose menu was opened"
    );
}

/// Duplicate process tables carry distinct widget ids and remain accessible:
/// two named filter fields at the 24 px target floor, two named sets of row
/// targets with unique node ids, and a named clickable sort header per table.
#[test]
fn a11y_duplicate_process_tables_are_named_and_distinct() {
    const SCREEN: (f32, f32) = (1920.0, 1600.0);
    let mut w = Walk::new();
    let mut app = dashboard();
    app.cfg.add_module(store::ModuleKind::ProcessTable);
    let f = w.settle(&mut app, SCREEN);
    let inputs: Vec<_> = f
        .nodes
        .iter()
        .filter(|n| n.role == egui::Role::TextInput && n.name() == Some("Filter processes"))
        .collect();
    assert_eq!(
        inputs.len(),
        2,
        "both tables expose a named filter field: {:?}",
        f.tree_text()
    );
    let ids: std::collections::BTreeSet<String> =
        inputs.iter().map(|n| format!("{:?}", n.id)).collect();
    assert_eq!(
        ids.len(),
        2,
        "the two filter fields must not share a widget id"
    );
    for n in &inputs {
        let r = n.rect.expect("filter field bounds");
        assert!(
            r[3] - r[1] >= crate::theme::INTERACTIVE_MIN_H - 0.5,
            "filter field below the pointer-target floor: {r:?}"
        );
    }
    let rows: Vec<_> = f
        .nodes
        .iter()
        .filter(|n| n.role == egui::Role::Row && n.name().is_some_and(|s| s.contains("(PID ")))
        .collect();
    assert!(
        rows.len() >= 2,
        "both tables' rows must be named: {}",
        rows.len()
    );
    let row_ids: std::collections::BTreeSet<String> =
        rows.iter().map(|n| format!("{:?}", n.id)).collect();
    assert_eq!(
        row_ids.len(),
        rows.len(),
        "duplicate table rows share a node id"
    );
    let cpu_headers = f
        .nodes
        .iter()
        .filter(|n| n.name() == Some("CPU%▼") && n.click)
        .count();
    assert!(
        cpu_headers >= 2,
        "each table must expose its own named CPU% sort header: {cpu_headers}"
    );
}

/// Finding A-7 (resolved): focus is visibly indicated everywhere a
/// keyboard user can land — buttons get egui's white frame
/// (`widgets.active`, white 1px frame, white text), a focused panel
/// title turns pure white and thickens its rule, a focused table row
/// paints an accent frame inside its first cell, and the focused
/// splitter repaints its handle line accent. Each assertion pins the
/// painted indication (paint_in captures fill/stroke, so the title's
/// rule thickening, visible on screen, is outside what is pinned
/// here; only its white text is).
#[test]
fn a11y_focus_visuals_on_buttons_titles_rows_and_splitter() {
    const SCREEN: (f32, f32) = (960.0, 1000.0);
    let mut w = Walk::new();
    let mut app = dashboard();
    let base = w.settle(&mut app, SCREEN);

    let button = to_rect(
        base.by_name("Settings")
            .and_then(|n| n.rect)
            .expect("Settings button"),
    );
    let title = to_rect(
        base.nodes
            .iter()
            .find(|n| n.name().is_some_and(|s| s.starts_with("v cpu")))
            .and_then(|n| n.rect)
            .expect("cpu title"),
    );
    let before_button = paint_in(&base.shapes, button);
    let before_title = paint_in(&base.shapes, title);

    // Button: focus paints a white frame (widgets.active) — visible.
    let (_, focused) = w
        .focus_matching(&mut app, SCREEN, 4, |n| n.name() == Some("Settings"))
        .expect("Settings must be focusable");
    let after_button = paint_in(&focused.shapes, button);
    assert_ne!(
        before_button, after_button,
        "a focused button must look different: {before_button:?} vs {after_button:?}"
    );
    assert!(
        after_button.iter().any(|p| p.contains("#FF_FF_FF")),
        "the focused button's frame must be white: {after_button:?}"
    );

    // Panel title: focus repaints the text pure white and thickens the
    // rule under it (finding A-7); the title also reads as a link, so
    // the cue must not be colour alone.
    let mut w = Walk::new();
    let mut app = dashboard();
    w.settle(&mut app, SCREEN);
    let (_, focused) = w
        .focus_matching(&mut app, SCREEN, 6, |n| {
            n.name().is_some_and(|s| s.starts_with("v cpu"))
        })
        .expect("panel title must be focusable");
    let after_title = paint_in(&focused.shapes, title);
    assert_ne!(
        before_title, after_title,
        "a focused panel title must show something"
    );
    let whites: Vec<&String> = after_title
        .iter()
        .filter(|p| p.contains("#FF_FF_FF"))
        .collect();
    assert_eq!(
        whites.len(),
        1,
        "a focused title's only pure-white paint must be its text (the rule is accent): {after_title:?}"
    );
    assert!(
        before_title.iter().all(|p| !p.contains("#FF_FF_FF")),
        "an unfocused title must not paint white text"
    );

    // Table row: focus paints an accent frame inside the first cell (A-7).
    let mut w = Walk::new();
    let mut app = dashboard();
    let base = w.settle(&mut app, SCREEN);
    let row_name = base
        .nodes
        .iter()
        .find(|n| n.role == egui::Role::Row && n.name().is_some_and(|s| s.contains("(PID ")))
        .and_then(|n| n.name())
        .expect("a named process row")
        .to_string();
    let row_rect = to_rect(
        base.nodes
            .iter()
            .find(|n| n.name() == Some(row_name.as_str()))
            .and_then(|n| n.rect)
            .expect("process row bounds"),
    );
    let before_row = paint_in(&base.shapes, row_rect);
    let (_, focused) = w
        .focus_matching(&mut app, SCREEN, 400, |n| {
            n.role == egui::Role::Row && n.name() == Some(row_name.as_str())
        })
        .expect("a process row must be focusable");
    let focused_rect = to_rect(
        focused
            .nodes
            .iter()
            .find(|n| n.name() == Some(row_name.as_str()))
            .and_then(|n| n.rect)
            .expect("focused process row bounds"),
    );
    let after_row = paint_in(&focused.shapes, focused_rect);
    assert_ne!(
        before_row, after_row,
        "a focused process row must look different"
    );
    assert!(
        after_row.iter().any(|p| p.contains("#5F_B3_E6")),
        "the focused row frame must be accent coloured: {after_row:?}"
    );

    // Drag handle: focus repaints its own line accent (finding A-7),
    // the same cue the rows get.
    let mut w = Walk::new();
    let mut app = dashboard();
    let base = w.settle(&mut app, SCREEN);
    let handle = to_rect(
        base.nodes
            .iter()
            .find(|n| n.role == egui::Role::Splitter)
            .and_then(|n| n.rect)
            .expect("the splitter must have bounds"),
    );
    let before = paint_in(&base.shapes, handle);
    let (_, focused) = w
        .focus_matching(&mut app, SCREEN, 20, |n| n.role == egui::Role::Splitter)
        .expect("the splitter must be focusable");
    let after = paint_in(&focused.shapes, handle);
    // Compare only the splitter's own painted line: tabbing through the
    // pane titles now scrolls them into view (A-5), which shifts the
    // background shapes inside this rect without touching the handle.
    let own_line = |shapes: &Vec<String>| -> Vec<String> {
        shapes
            .iter()
            .filter(|s| s.starts_with("line stroke"))
            .cloned()
            .collect()
    };
    // Dedupe: the pane border line shares this rect before the scroll
    // and moves out of it after the focus scroll (A-5).
    let mut before_lines = own_line(&before);
    before_lines.sort();
    before_lines.dedup();
    let mut after_lines = own_line(&after);
    after_lines.sort();
    after_lines.dedup();
    assert_ne!(
        before_lines, after_lines,
        "a focused splitter must paint a visible focus indicator"
    );
    assert!(
        after_lines.iter().any(|p| p.contains("#5F_B3_E6")),
        "the focused splitter line must be accent coloured: {after_lines:?}"
    );
}

/// Invariant (passes): LIVE and STALE are words as well as colours, and the
/// stale frame also states the sample age — the state never depends on hue
/// alone (WCAG 1.4.1).
#[test]
fn a11y_status_state_is_not_colour_only() {
    let mut w = Walk::new();
    let mut app = dashboard();
    let f = w.settle(&mut app, (960.0, 1000.0));
    assert!(
        f.tree_text().iter().any(|t| t.contains("LIVE")),
        "LIVE must be exposed as text"
    );

    let mut app = dashboard();
    fake_state(&app, client::now_ms() - 5_000);
    let mut w = Walk::new();
    let f = w.frame_age(&mut app, (960.0, 1000.0), vec![], Some(5_000));
    let tree = f.tree_text();
    assert!(
        tree.iter().any(|t| t.contains("STALE")),
        "STALE must be exposed as text: {tree:?}"
    );
    assert!(
        tree.iter().any(|t| t.starts_with("age ")),
        "the stale frame must also state the sample age in words: {tree:?}"
    );
    assert!(
        !tree.iter().any(|t| t.contains("LIVE")),
        "STALE and LIVE must not both show"
    );
}

/// Invariant (passes) with one pinned fact: at 150% and 200% zoom no visible
/// text overlaps and the panes stay reachable. Measured: at 200% the
/// memory/disk meters start clipped (painted outside the top pane's clip
/// rect). The wheel scroll that reveals them is pointer-only — the keyboard
/// path is pinned separately by
/// `a11y_keyboard_cannot_reveal_the_values_clipped_at_200_percent`, so the
/// audit does not claim WCAG 1.4.4 for keyboard users. The per-shape census
/// is pinned here: it is the evidence for A-5's table.
#[test]
fn a11y_zoom_paints_no_overlapping_text_and_keeps_panes_reachable() {
    let mut census = vec![];
    for zoom in [1.0f32, 1.5, 2.0] {
        let mut w = Walk::at_zoom(zoom);
        let mut app = dashboard();
        let f = w.settle(&mut app, (960.0, 1000.0));
        census.push((zoom, f.text_census()));
        let overlaps = f.visible_text_overlaps();
        assert!(
            overlaps.is_empty(),
            "zoom {zoom}: overlapping text {overlaps:?}"
        );
        let visible: Vec<String> = f.visible_texts().into_iter().map(|(_, t)| t).collect();
        for expected in ["EbbTop", "Settings", "v cpu"] {
            assert!(
                visible.iter().any(|t| t.contains(expected)),
                "zoom {zoom}: {expected:?} is not visible: {visible:?}"
            );
        }
        let proc_visible = visible.iter().any(|t| t.starts_with("v proc"));
        assert!(
            proc_visible || app.group_scroll_max > 0.0,
            "zoom {zoom}: proc table unreachable"
        );
    }

    // At 200% the mem/disk meters are clipped until the top pane is scrolled.
    let visible =
        |f: &Frame| -> Vec<String> { f.visible_texts().into_iter().map(|(_, t)| t).collect() };
    let mut w = Walk::at_zoom(2.0);
    let mut app = dashboard();
    let f = w.settle(&mut app, (960.0, 1000.0));
    assert!(
        !visible(&f).iter().any(|t| t == "Used"),
        "the 200% clipping finding changed: mem values are visible without scrolling"
    );
    let mut events = vec![egui::Event::PointerMoved(egui::pos2(200.0, 150.0))];
    for _ in 0..10 {
        events.push(egui::Event::MouseWheel {
            unit: egui::MouseWheelUnit::Point,
            delta: egui::vec2(0.0, -60.0),
            phase: egui::TouchPhase::Move,
            source: egui::MouseWheelSource::Unknown,
            modifiers: Default::default(),
        });
    }
    w.frame(&mut app, (960.0, 1000.0), events);
    let mut f = w.frame(&mut app, (960.0, 1000.0), vec![]);
    for _ in 0..3 {
        f = w.frame(&mut app, (960.0, 1000.0), vec![]);
    }
    assert!(
        visible(&f).iter().any(|t| t == "Used"),
        "scrolling the top pane must reveal the clipped mem values: {:?}",
        visible(&f)
    );

    // The census behind the report's zoom table (visible, fully clipped).
    eprintln!("zoom census (visible, clipped): {census:?}");
    assert_eq!(
        census,
        // Issue 17 adds one visible text run at 100%: the configured host's
        // agent-version chip in the status bar. Higher zooms still clip it.
        // #137 adds one more: the top-bar Spikes control (hidden below
        // 720 px, so only the 100% census moves). Issue #143 adds 18 more
        // at 100%: the two GPU% / VRAM headers plus both values on each of
        // the nine visible process rows (the higher zooms clip the table
        // rows, so only the 100% census moves).
        vec![(1.0, (195, 3)), (1.5, (82, 12)), (2.0, (63, 18))],
        "the zoom text census moved; update A-5's table instead of widening the finding"
    );
}

/// Findings A-5/A-8 (resolved): at 150-200% zoom the top panes start
/// clipped in their scroll area. Tabbing to a pane title scrolls that
/// pane into view (`panel_full` gained-focus scroll), so the clipped
/// meter values become readable without a pointer; the splitter moves
/// with arrow/Page keys. Global keys alone still scroll nothing: the
/// recovery path is pane-title focus.
#[test]
fn a11y_keyboard_reveals_the_values_clipped_at_200_percent() {
    const SCREEN: (f32, f32) = (960.0, 1000.0);
    let visible =
        |f: &Frame| -> Vec<String> { f.visible_texts().into_iter().map(|(_, t)| t).collect() };

    // Each pane is proved by its OWN values, not by a shared label: at 200 %
    // the viewport is small enough that revealing the disk pane scrolls the
    // memory pane out, so "Used" is the memory case's marker only.
    for (target, marker) in [("v mem", "Used"), ("v disk", "nvme0n1")] {
        let mut w = Walk::at_zoom(2.0);
        let mut app = dashboard();
        let f = w.settle(&mut app, SCREEN);
        assert!(
            !visible(&f).iter().any(|t| t == marker),
            "setup: {marker} must start clipped at 200%"
        );
        w.focus_matching(&mut app, SCREEN, 20, |n| match n.name() {
            Some(name) => name.starts_with(target),
            None => false,
        })
        .unwrap_or_else(|| panic!("{target} must be focusable with Tab"));
        // Focus alone scrolls the pane in; give egui's scroll
        // animation frames to land.
        let mut revealed = false;
        for _ in 0..30 {
            let f = w.frame(&mut app, SCREEN, vec![]);
            if visible(&f).iter().any(|t| t == marker) {
                revealed = true;
                break;
            }
        }
        assert!(
            revealed,
            "focusing {target} must scroll the clipped values into view (A-5)"
        );
    }

    // Global keys with nothing but the default focus still scroll
    // nothing: recovery is pane-title focus, asserted above.
    let mut w = Walk::at_zoom(2.0);
    let mut app = dashboard();
    w.settle(&mut app, SCREEN);
    for k in [egui::Key::PageDown, egui::Key::End, egui::Key::ArrowDown] {
        w.frame(&mut app, SCREEN, vec![key(k)]);
        let f = w.frame(&mut app, SCREEN, vec![]);
        assert!(
            !visible(&f).iter().any(|t| t == "Used"),
            "global {k:?} alone must not reveal (recovery is pane-title focus)"
        );
    }

    // Splitter keyboard operation (A-8): arrows move the ratio in
    // 0.02 steps, Page keys in 0.10 steps, same clamp as dragging.
    let mut w = Walk::at_zoom(2.0);
    let mut app = dashboard();
    w.settle(&mut app, SCREEN);
    let before = app.cfg.top_frac;
    w.focus_matching(&mut app, SCREEN, 20, |n| n.role == egui::Role::Splitter)
        .expect("the splitter must be focusable");
    w.frame(&mut app, SCREEN, vec![key(egui::Key::ArrowDown)]);
    w.frame(&mut app, SCREEN, vec![]);
    assert!(
        (app.cfg.top_frac - (before + 0.02)).abs() < 1e-6,
        "ArrowDown must raise top_frac by 0.02 ({} -> {})",
        before,
        app.cfg.top_frac
    );
    w.frame(&mut app, SCREEN, vec![key(egui::Key::ArrowUp)]);
    w.frame(&mut app, SCREEN, vec![]);
    assert!(
        (app.cfg.top_frac - before).abs() < 1e-6,
        "ArrowUp must restore top_frac ({} -> {})",
        before,
        app.cfg.top_frac
    );
    w.frame(&mut app, SCREEN, vec![key(egui::Key::PageDown)]);
    w.frame(&mut app, SCREEN, vec![]);
    assert!(
        (app.cfg.top_frac - (before + 0.10)).abs() < 1e-6,
        "PageDown must raise top_frac by 0.10 ({} -> {})",
        before,
        app.cfg.top_frac
    );
}

/// Invariant (passes): zoom is a real feature of this build — the egui
/// shortcuts work (Ctrl/Cmd + = / - / 0), the factor lives in `Options`, eframe
/// persists egui memory, and the factor survives a serialization round trip
/// (what the app.ron store writes).
#[test]
fn a11y_keyboard_zoom_works_and_persists() {
    let cmd = egui::Modifiers::CTRL | egui::Modifiers::COMMAND;
    let press = |k| egui::Event::Key {
        key: k,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: cmd,
    };
    let mut w = Walk::new();
    let mut app = dashboard();
    w.settle(&mut app, (960.0, 1000.0));
    assert_eq!(w.ctx.zoom_factor(), 1.0);

    for (k, want) in [
        (egui::Key::Equals, 1.1),
        (egui::Key::Plus, 1.2),
        (egui::Key::Minus, 1.1),
        (egui::Key::Num0, 1.0),
    ] {
        w.frame(&mut app, (960.0, 1000.0), vec![press(k)]);
        w.frame(&mut app, (960.0, 1000.0), vec![]);
        assert_eq!(
            w.ctx.zoom_factor(),
            want,
            "shortcut {k:?} must set zoom {want}"
        );
    }

    w.ctx.set_zoom_factor(1.7);
    w.frame(&mut app, (960.0, 1000.0), vec![]);
    let opts = w.ctx.memory(|m| m.options.clone());
    assert_eq!(
        opts.zoom_factor, 1.7,
        "the zoom factor must live in egui Options"
    );
    let json = serde_json::to_string(&opts).expect("Options must serialize");
    let back: egui::Options = serde_json::from_str(&json).expect("Options must deserialize");
    assert_eq!(
        back.zoom_factor, 1.7,
        "zoom must survive a persistence round trip"
    );
    assert!(
        eframe::App::persist_egui_memory(&app),
        "eframe must persist egui memory"
    );
}

/// A-3's class, for the Settings window: egui does not move focus into a window
/// it opens, so Tab used to walk the status bar and every pane before reaching
/// the window (measured: 10 presses to reach its first control). The window now
/// focuses its active tab on the opening frame and never again, so a later Tab
/// can still leave it.
#[test]
fn a11y_settings_takes_focus_when_it_opens() {
    const SCREEN: (f32, f32) = (960.0, 1000.0);
    let mut w = Walk::new();
    let mut app = dashboard();
    app.onboard = None;
    app.settings_open = true;
    app.settings_tab = SettingsTab::Display;

    let f = w.settle(&mut app, SCREEN);
    assert_eq!(
        f.focus().and_then(|n| n.name()).map(str::to_string),
        Some("Display".to_string()),
        "opening Settings must focus its active tab, not leave focus on the dashboard"
    );

    // The window's own controls must be where the tab order continues.
    let f = w.tab(&mut app, SCREEN);
    let next = f.focus().and_then(|n| n.name()).map(str::to_string);
    assert!(
        matches!(
            next.as_deref(),
            Some("Modules") | Some("Theme") | Some("Connection") | Some("Updates")
        ),
        "one Tab from the active tab must stay inside the window, got {next:?}"
    );

    // Focus must not be re-grabbed on later frames: Shift+Tab back to the
    // active tab, then Tab away in the other direction, and focus must obey.
    let _ = w.frame(&mut app, SCREEN, vec![shift_tab()]);
    let f = w.frame(&mut app, SCREEN, vec![]);
    assert_eq!(
        f.focus().and_then(|n| n.name()).map(str::to_string),
        Some("Display".to_string()),
        "Shift+Tab must return to the active tab"
    );
    let _ = w.frame(&mut app, SCREEN, vec![shift_tab()]);
    let f = w.frame(&mut app, SCREEN, vec![]);
    let back = f;
    assert_ne!(
        back.focus().and_then(|n| n.name()).map(str::to_string),
        Some("Display".to_string()),
        "focus must be able to leave the tab row, so the window is not a focus trap"
    );

    // Closing and reopening takes focus again: the one-shot marker is cleared
    // while the window is shut, not left set from the previous open.
    app.settings_open = false;
    let _ = w.settle(&mut app, SCREEN);
    app.settings_open = true;
    let f = w.settle(&mut app, SCREEN);
    assert_eq!(
        f.focus().and_then(|n| n.name()).map(str::to_string),
        Some("Display".to_string()),
        "reopening Settings must focus the active tab again"
    );
}

/// Invariant (passes): Settings is reachable from the keyboard with the
/// platform's own chord — `Ctrl+,` on Windows/Linux, `⌘,` on macOS, one
/// `Modifiers::COMMAND` shortcut for both. The chord is consumed at the top of
/// `draw()` through `consume_shortcut`, so it fires with the process filter
/// holding the keyboard and never types the comma into the field, while a
/// plain `,` with no modifier still types. A second press while Settings is
/// open is a no-op: an accidental chord must not discard the window's unsaved
/// edits.
#[test]
fn a11y_key_command_comma_opens_settings() {
    const SCREEN: (f32, f32) = (960.0, 1000.0);
    let chord = |pressed: bool| egui::Event::Key {
        key: egui::Key::Comma,
        physical_key: None,
        pressed,
        repeat: false,
        modifiers: egui::Modifiers::COMMAND,
    };
    let tabs_painted = |f: &Frame| {
        ["Sources", "Display", "Connection"]
            .iter()
            .all(|t| f.texts.iter().any(|s| s == t))
    };

    // Unfocused: nothing has focus yet, and one press opens Settings.
    let mut w = Walk::new();
    let mut app = dashboard();
    w.settle(&mut app, SCREEN);
    assert!(!app.settings_open, "setup: the dashboard starts closed");
    w.frame(&mut app, SCREEN, vec![chord(true)]);
    assert!(app.settings_open, "Ctrl+, / ⌘, must open Settings");
    // egui only knows the window's size after its first frame, so the contents
    // paint on the frame after the chord (the spec allows same frame or next).
    let f = w.frame(&mut app, SCREEN, vec![]);
    assert!(
        tabs_painted(&f),
        "the Settings tabs must paint by the frame after the chord opens"
    );
    w.frame(&mut app, SCREEN, vec![chord(false)]);
    assert!(
        app.settings_open,
        "releasing the chord must not close Settings"
    );

    // Already open: a second press is a no-op, pressed with focus inside the
    // window. Focus the Agent URL field the way a screen reader does (an
    // AccessKit `Focus` action on its node) rather than walking the ~400 tab
    // stops that the process table contributes. The unsaved edits are the
    // proof — opening again would re-seed `url_edit` from the saved config.
    app.url_edit = "ws://unsaved".into();
    app.token_edit = "typed-token".into();
    let f = w.settle(&mut app, SCREEN);
    // The grid draws a `Agent URL` label beside a field that also carries that
    // accessible name, so the lookup pins the role: the node this test focuses
    // is the input, and a label that happens to arrive in the same frame delta
    // must not be mistaken for it.
    let agent_url = f
        .nodes
        .iter()
        .find(|n| n.role == egui::Role::TextInput && n.name() == Some("Agent URL"))
        .expect("the Settings connection URL input must be in the tree");
    let target = agent_url.id;
    w.frame(
        &mut app,
        SCREEN,
        vec![egui::Event::AccessKitActionRequest(
            egui::accesskit::ActionRequest {
                action: Action::Focus,
                target_tree: egui::accesskit::TreeId::ROOT,
                target_node: target,
                data: None,
            },
        )],
    );
    let f = w.frame(&mut app, SCREEN, vec![]);
    assert_eq!(
        f.focus().map(|n| n.id),
        Some(target),
        "setup: the Agent URL field must hold focus inside Settings"
    );
    w.frame(&mut app, SCREEN, vec![chord(true)]);
    let f = w.frame(&mut app, SCREEN, vec![]);
    assert!(app.settings_open, "a second chord must not close Settings");
    assert_eq!(
        app.url_edit, "ws://unsaved",
        "a second chord must not reset the unsaved URL edit"
    );
    assert_eq!(
        app.token_edit, "typed-token",
        "a second chord must not clear the unsaved token edit"
    );
    assert_eq!(
        f.focus().map(|n| n.id),
        Some(target),
        "a second chord must not move focus out of the field"
    );

    // Back on the dashboard with the filter holding the keyboard: the chord
    // still opens Settings, and the comma does not land in the filter.
    app.settings_open = false;
    w.settle(&mut app, SCREEN);
    w.frame(&mut app, SCREEN, vec![key(egui::Key::Slash)]);
    let f = w.frame(&mut app, SCREEN, vec![]);
    assert_eq!(
        f.focus().and_then(|n| n.name()),
        Some("Filter processes"),
        "setup: `/` must focus the process filter"
    );
    w.frame(&mut app, SCREEN, vec![chord(true)]);
    assert!(
        app.settings_open,
        "the chord must open Settings while the filter has focus"
    );
    assert_eq!(
        process_filter(&app.cfg),
        "",
        "the chord must not type a comma into the focused filter"
    );
    let f = w.frame(&mut app, SCREEN, vec![]);
    assert!(
        tabs_painted(&f),
        "the Settings tabs must paint with the filter focused"
    );

    // The chord consumes only the modified press: `,` alone still types.
    app.settings_open = false;
    w.settle(&mut app, SCREEN);
    w.frame(&mut app, SCREEN, vec![key(egui::Key::Slash)]);
    w.frame(&mut app, SCREEN, vec![text(",")]);
    assert_eq!(
        process_filter(&app.cfg),
        ",",
        "`,` with no modifier must still type into the filter"
    );
    assert!(!app.settings_open, "a bare comma must not open Settings");
}

/// Invariant (passes): the pairing wizard is operable from the keyboard alone —
/// type the three fields, open the code prompt, type a code, start the
/// exchange. `Save and connect` stays disabled because no green Test has run,
/// so keyboard use does not bypass the Save gate.
#[test]
fn a11y_keyboard_operates_the_pairing_wizard() {
    const SCREEN: (f32, f32) = (960.0, 1000.0);
    let mut w = Walk::new();
    let mut app = App::with(Config::default(), None, TokenSource::Missing, None);
    app.onboard = Some(Onboard::default());
    w.settle(&mut app, SCREEN);

    w.focus_matching(&mut app, SCREEN, 30, |n| n.name() == Some("Name"))
        .expect("the Name field must be reachable with Tab");
    w.frame(&mut app, SCREEN, vec![text("lab")]);
    assert_eq!(app.onboard.as_ref().map(|o| o.name.as_str()), Some("lab"));

    w.focus_matching(&mut app, SCREEN, 4, |n| n.name() == Some("URL"))
        .expect("the URL field must follow the Name field");
    w.frame(&mut app, SCREEN, vec![text("127.0.0.1:1")]);
    assert_eq!(
        app.onboard.as_ref().map(|o| o.url.as_str()),
        Some("127.0.0.1:1")
    );

    w.focus_matching(&mut app, SCREEN, 4, |n| n.name() == Some("Agent token"))
        .expect("the token field must follow the URL field");
    // The global `/` shortcut focuses the filter; it must not steal the
    // character or the focus while a text field is being typed into (A-10).
    for ev in [text("t0"), key(egui::Key::Slash), text("/"), text("ken")] {
        w.frame(&mut app, SCREEN, vec![ev]);
    }
    assert_eq!(
        app.onboard.as_ref().map(|o| o.token.as_str()),
        Some("t0/ken")
    );
    let f = w.frame(&mut app, SCREEN, vec![]);
    assert_eq!(
        f.focus().and_then(|n| n.name()),
        Some("Agent token"),
        "typing `/` must not move focus out of the field"
    );

    w.focus_matching(&mut app, SCREEN, 8, |n| {
        n.name() == Some("Use a pairing code")
    })
    .expect("Use a pairing code must be reachable with Tab");
    w.frame(&mut app, SCREEN, vec![key(egui::Key::Space)]);
    assert!(
        app.onboard.as_ref().and_then(|o| o.pair.as_ref()).is_some(),
        "the code step must open"
    );
    w.frame(&mut app, SCREEN, vec![]);
    w.focus_matching(&mut app, SCREEN, 30, |n| n.name() == Some("Pairing code"))
        .expect("the pairing-code field must be reachable with Tab");
    w.frame(&mut app, SCREEN, vec![text("123456")]);
    assert_eq!(
        app.onboard
            .as_ref()
            .and_then(|o| o.pair.as_ref())
            .map(|p| p.code.clone()),
        Some("123456".to_string())
    );

    // Start the exchange. The address has no listener, so the worker fails on
    // its own thread; the keyboard path is what this test proves.
    w.focus_matching(&mut app, SCREEN, 6, |n| n.name() == Some("Pair"))
        .expect("Pair must be reachable with Tab");
    w.frame(&mut app, SCREEN, vec![key(egui::Key::Space)]);
    assert!(
        app.onboard
            .as_ref()
            .and_then(|o| o.pair.as_ref())
            .is_some_and(|p| p.busy),
        "Space on Pair must start the exchange"
    );

    let f = w.frame(&mut app, SCREEN, vec![]);
    let save = f
        .by_name("Save and connect")
        .expect("Save and connect must be in the tree");
    assert!(save.disabled, "Save must stay disabled until a green Test");
}

/// Issue 39: the Sources add row's token field is a named password input that
/// Tab reaches, and the Connection tab's field is a named input that is
/// disabled (visibly and in the tree) only while there is no source, and enabled
/// once one exists — including a source with no credential yet, which is the
/// state the field is there to fix. Both are read from the AccessKit tree a
/// platform adapter would actually receive.
#[test]
fn a11y_token_fields_are_named_and_the_gate_is_reflected() {
    const SCREEN: (f32, f32) = (960.0, 1000.0);

    // Sources: the add row's three fields and Add are all reachable with a
    // name, and the token field is a PasswordInput.
    let mut w = Walk::new();
    let mut app = App::with(Config::default(), Some("t".into()), TokenSource::Env, None);
    app.onboard = None;
    app.settings_open = true;
    app.settings_tab = SettingsTab::Sources;
    w.settle(&mut app, SCREEN);

    let mut seen: Vec<&'static str> = vec![];
    for want in ["New source name", "New source URL", "New source token"] {
        let found = w
            .focus_matching(&mut app, SCREEN, 40, |n| n.name() == Some(want))
            .unwrap_or_else(|| panic!("{want:?} must be reachable with Tab"));
        let node = found
            .1
            .by_name(want)
            .expect("the field is in the tree after focus");
        seen.push(want);
        if want == "New source token" {
            assert_eq!(
                node.role_name(),
                "PasswordInput",
                "the add row's token field must not expose its value as text"
            );
        }
    }
    assert_eq!(seen.len(), 3, "all three add-row fields are Tab stops");
    // The password field never renders the typed value.
    app.source_token_edit = SENTINEL.into();
    let f = w.frame(&mut app, SCREEN, vec![]);
    assert!(
        !f.tree_text().iter().any(|t| t.contains(SENTINEL)),
        "the add-row token reached the accessibility tree"
    );

    // Connection, fresh install: the field is present, named, and disabled.
    let mut w = Walk::new();
    let mut app = App::with(Config::default(), None, TokenSource::Missing, None);
    app.onboard = None;
    app.settings_open = true;
    app.settings_tab = SettingsTab::Connection;
    let f = w.settle(&mut app, SCREEN);
    let tok = f
        .by_name("Agent token")
        .expect("the Connection token field must stay in the tree, just disabled");
    assert!(tok.disabled, "a fresh install must disable the token field");
    assert!(
        f.texts
            .iter()
            .any(|t| t.contains("the token field unlocks once there is a source")),
        "the gate's reason is not drawn: {:?}",
        f.texts
    );

    // Connection, one source exists: enabled, same name and role.
    let mut w = Walk::new();
    let mut app = App::with(
        two_source_cfg(),
        Some("t".into()),
        TokenSource::Keyring,
        None,
    );
    app.onboard = None;
    app.settings_open = true;
    app.settings_tab = SettingsTab::Connection;
    let f = w.settle(&mut app, SCREEN);
    let tok = f.by_name("Agent token").expect("token field in the tree");
    assert!(
        !tok.disabled,
        "a stored credential must enable the token field on launch"
    );
}

/// Finding A-9 (resolved): connection-state changes are announced
/// through an Alert live node in the status bar (kill notes take the
/// same channel); the badge text itself stays static.
#[test]
fn a11y_status_changes_are_announced() {
    let mut w = Walk::new();
    let mut app = dashboard();
    let f = w.settle(&mut app, (960.0, 1000.0));
    let alert = f
        .nodes
        .iter()
        .find(|n| n.role == egui::Role::Alert)
        .expect("a live Alert node must carry the state");
    assert!(
        alert.name().is_some_and(|s| s.contains("LIVE")),
        "live alert must announce LIVE: {alert:?}"
    );
    assert!(
        f.nodes.iter().any(|n| n.name() == Some(" LIVE ")
            && matches!(n.role, egui::Role::Label | egui::Role::TextRun)),
        "the badge is still static text"
    );
    // Age the sample past STALE_MS: the announcement flips with the badge.
    let f = w.frame_age(&mut app, (960.0, 1000.0), vec![], Some(5_000));
    let alert = f
        .nodes
        .iter()
        .find(|n| n.role == egui::Role::Alert)
        .expect("alert node must persist across the transition");
    assert!(
        alert.name().is_some_and(|s| s.contains("STALE")),
        "stale alert must announce STALE: {alert:?}"
    );
}

/// Finding A-11 (partial): nodes this app creates itself (rows, meters,
/// headers, the Alert live region) carry the active UI language tag, so
/// a screen reader switches voice for their text. egui's own widgets do
/// not set the property yet (egui 0.37's AccessKit adapter never calls
/// `set_language`), so built-in widget text stays untagged upstream.
#[test]
fn a11y_custom_nodes_carry_the_ui_language() {
    let mut w = Walk::new();
    let mut app = dashboard();
    app.cfg.language = "zh-Hans-CN".to_string();
    let f = w.settle(&mut app, (960.0, 1000.0));
    let alert = f
        .nodes
        .iter()
        .find(|n| n.role == egui::Role::Alert)
        .expect("alert node");
    assert_eq!(
        alert.language.as_deref(),
        Some("zh-Hans-CN"),
        "alert node must carry the UI language: {alert:?}"
    );
    let row = f
        .nodes
        .iter()
        .find(|n| n.role == egui::Role::Row)
        .expect("a Row node");
    assert_eq!(
        row.language.as_deref(),
        Some("zh-Hans-CN"),
        "row node must carry the UI language: {row:?}"
    );
    assert!(
        f.nodes
            .iter()
            .any(|n| n.role == egui::Role::Label && n.language.as_deref() == Some("zh-Hans-CN")),
        "painted meter labels must carry the UI language"
    );
}

/// Finding A-11 (resolved at the tree level, issue #91): egui 0.37's
/// AccessKit adapter never sets `language`, so an output-hook post-pass
/// (`AccessKitLanguagePlugin` in l10n.rs) tags every node in the update —
/// the root, egui's own built-in widgets (buttons, fields, menus) and the
/// nodes this app creates itself — with the active BCP-47 tag, for each of
/// the three shipped locales. Spoken-voice verification on a native
/// screen reader is issue #92, not this tree dump.
#[test]
fn a11y_every_node_carries_the_ui_language() {
    for loc in Locale::ALL {
        let mut w = Walk::new();
        let mut app = dashboard();
        app.cfg.language = loc.id().to_string();
        let f = w.settle(&mut app, (960.0, 1000.0));
        assert!(!f.nodes.is_empty(), "{loc}: the tree must not be empty");
        let root_id = egui::accesskit_root_id().accesskit_id();
        let root = f
            .nodes
            .iter()
            .find(|n| n.id == root_id)
            .unwrap_or_else(|| panic!("{loc}: the tree root must be present"));
        assert_eq!(
            root.language.as_deref(),
            Some(loc.id()),
            "{loc}: the root node must carry the UI language: {root:?}"
        );
        let untagged: Vec<String> = f
            .nodes
            .iter()
            .filter(|n| n.language.as_deref() != Some(loc.id()))
            .map(|n| format!("{:?} name={:?} language={:?}", n.role, n.name(), n.language))
            .collect();
        assert!(
            untagged.is_empty(),
            "{loc}: every node must carry the UI language, untagged: {untagged:?}"
        );
        assert!(
            f.nodes
                .iter()
                .any(|n| n.role == egui::Role::Button && n.language.as_deref() == Some(loc.id())),
            "{loc}: built-in Button nodes must carry the UI language"
        );
    }
}

/// Finding A-10 (resolved for the dashboard): the `/` shortcut focuses
/// the filter only when no text field holds focus. While typing in the
/// filter itself, `/` stays a character. A platform delivers a typed
/// character as the key press plus the text, so both events go in:
/// injecting `Text` alone would pass even with the guard deleted (the
/// already-focused filter inserts it either way) and prove nothing
/// about the key path.
#[test]
fn a11y_slash_typed_into_the_filter_stays_text() {
    let mut w = Walk::new();
    let mut app = dashboard();
    w.settle(&mut app, (960.0, 1000.0));
    w.focus_matching(&mut app, (960.0, 1000.0), 400, |n| {
        n.name() == Some("Filter processes")
    })
    .expect("the filter must be Tab-reachable");
    w.frame(
        &mut app,
        (960.0, 1000.0),
        vec![key(egui::Key::Slash), text("a/b")],
    );
    assert_eq!(
        process_filter(&app.cfg),
        "a/b",
        "typing / into the focused filter must insert it, not steal focus"
    );
}

/// The other arm of A-10: with no text field focused, `/` must focus
/// the filter — and the slash that focuses must not also type itself
/// into the field it just focused. Following text lands in the filter.
#[test]
fn a11y_slash_outside_text_fields_focuses_the_filter() {
    const SCREEN: (f32, f32) = (960.0, 1000.0);
    let mut w = Walk::new();
    let mut app = dashboard();
    let settled = w.settle(&mut app, SCREEN);
    assert!(
        !settled
            .focus()
            .is_some_and(|n| n.role == egui::Role::TextInput),
        "the test needs no text field focused, got {:?} {:?}",
        settled.focus().map(|n| n.role_name()),
        settled.focus().and_then(|n| n.name())
    );
    let f = w.frame(&mut app, SCREEN, vec![key(egui::Key::Slash), text("/")]);
    assert_eq!(
        f.focus().and_then(|n| n.name()),
        Some("Filter processes"),
        "pressing / outside a text field must focus the filter"
    );
    assert_eq!(
        process_filter(&app.cfg),
        "",
        "the slash that focuses the filter must not type itself into it"
    );
    w.frame(&mut app, SCREEN, vec![text("cpu")]);
    assert_eq!(
        process_filter(&app.cfg),
        "cpu",
        "following text must land in the filter"
    );
}

/// A-10's non-filter arm: every text field outside the dashboard lives
/// in Settings (including the pairing code field, rendered from
/// Settings). While one holds the keyboard, `/` is a character there:
/// it must arrive in that field, and focus must never jump to the
/// (not even drawn) filter.
#[test]
fn a11y_slash_in_a_settings_field_stays_text() {
    const SCREEN: (f32, f32) = (960.0, 1000.0);
    let mut w = Walk::new();
    let mut app = dashboard();
    app.onboard = None;
    app.settings_open = true;
    app.settings_tab = SettingsTab::Connection;
    w.settle(&mut app, SCREEN);
    w.focus_matching(&mut app, SCREEN, 400, |n| n.name() == Some("Agent URL"))
        .expect("the Agent URL field must be Tab-reachable");
    let before = app.url_edit.clone();
    let f = w.frame(&mut app, SCREEN, vec![key(egui::Key::Slash), text("/")]);
    assert_eq!(
        app.url_edit,
        format!("{before}/"),
        "typing / into a Settings field must insert it at the cursor"
    );
    assert_ne!(
        f.focus().and_then(|n| n.name()),
        Some("Filter processes"),
        "the / shortcut must not steal focus from a Settings field"
    );
    assert_eq!(
        process_filter(&app.cfg),
        "",
        "the filter must stay empty and unfocused"
    );
}

/// A single-letter shortcut must be inert while a text field holds the
/// keyboard. `p` is a character a user types into the process filter; the pin
/// shortcut sits on the same key, so without the guard every "p" typed into a
/// filter toggles the pin on whatever row happens to be selected.
#[test]
fn a11y_p_typed_into_the_filter_is_not_the_pin_shortcut() {
    const SCREEN: (f32, f32) = (960.0, 1000.0);
    let mut w = Walk::new();
    let mut app = dashboard();
    w.settle(&mut app, SCREEN);

    // Select a row, so the shortcut has something to pin.
    w.frame(&mut app, SCREEN, vec![key(egui::Key::ArrowDown)]);
    let selected = app.selected.expect("ArrowDown must select a row");

    w.focus_matching(&mut app, SCREEN, 60, |n| {
        n.name() == Some("Filter processes")
    })
    .expect("the filter must be reachable with Tab");

    // A platform delivers a typed character as the key press plus the text.
    w.frame(&mut app, SCREEN, vec![key(egui::Key::P), text("p")]);
    assert_eq!(
        process_filter(&app.cfg),
        "p",
        "the character must reach the filter"
    );
    assert!(
        app.pinned.is_none(),
        "typing \"p\" into the filter pinned pid {selected}"
    );

    // The same key outside a text field still pins: the guard must not
    // disable the shortcut, only stop it stealing a typed character.
    set_process_filter(&mut app.cfg, "");
    w.focus_matching(&mut app, SCREEN, 60, |n| n.name() == Some("Pin"))
        .expect("the Pin button must be reachable with Tab");
    w.frame(&mut app, SCREEN, vec![key(egui::Key::P)]);
    assert_eq!(
        app.pinned.map(|(pid, _)| pid),
        Some(selected),
        "P with no text field focused must pin the selected row"
    );
}

/// Finding A-12 (resolved for controls and row pitch): WCAG 2.2 AA 2.5.8
/// Target Size (Minimum). The interactive minimum is one constant
/// (`theme::INTERACTIVE_MIN_H`, 24px) applied as the egui interact-size
/// floor for controls and as the floor for table `row_h`, so buttons,
/// check boxes, drop-downs, text fields, table rows, pane titles and
/// table headers all measure at least 24px. Plain readout labels stay
/// text-height: with the screen reader on, egui marks every label
/// focusable with a Click action, but the app handles no click on a
/// readout, so it is not a pointer target; their exact count is pinned
/// below so a new sub-24 interactive label cannot sneak in unmeasured.
#[test]
fn wcag_258_pointer_targets_meet_the_minimum() {
    let mut w = Walk::new();
    let mut app = dashboard();
    let f = w.settle(&mut app, (960.0, 1000.0));

    // 1. Every click-sensing control's height, by role. Text the app paints for
    //    reading is excluded: only nodes that advertise a Click action are
    //    pointer targets, and a label with no click action is not one.
    let mut heights: std::collections::BTreeMap<String, Vec<f32>> = Default::default();
    let mut click_rects: Vec<(String, egui::Rect)> = Vec::new();
    for n in f.nodes.iter() {
        if !n.click {
            continue;
        }
        let Some(r) = n.rect else { continue };
        let rect = egui::Rect::from_min_max(egui::pos2(r[0], r[1]), egui::pos2(r[2], r[3]));
        let h = r[3] - r[1];
        let wpx = r[2] - r[0];
        if h <= 0.5 || wpx <= 0.5 {
            continue;
        }
        // A scrollbar is a continuous track, not a discrete target.
        if matches!(n.role, egui::Role::ScrollBar) {
            continue;
        }
        heights.entry(format!("{:?}", n.role)).or_default().push(h);
        click_rects.push((format!("{:?} {:?}", n.role, n.name()), rect));
    }
    let mut report: Vec<String> = Vec::new();
    for (role, hs) in heights.iter_mut() {
        hs.sort_by(|a, b| a.partial_cmp(b).unwrap());
        report.push(format!("{role} {}x h={:.1}", hs.len(), hs[hs.len() - 1]));
    }
    report.sort();
    println!("2.5.8 click-target heights: {}", report.join(", "));

    // Controls meet the floor by the interact-size minimum, not by text height.
    let button_max = f
        .nodes
        .iter()
        .filter(|n| n.click && matches!(n.role, egui::Role::Button))
        .filter_map(|n| n.rect.map(|r| r[3] - r[1]))
        .fold(0.0f32, f32::max);
    assert!(
        (button_max - 24.0).abs() < 0.6,
        "pinned: every button is 24 px high (measured {button_max:.1})"
    );
    for role in ["CheckBox", "ComboBox", "TextInput"] {
        let min_h = heights[role].iter().copied().fold(f32::INFINITY, f32::min);
        assert!(
            min_h >= 24.0,
            "{role} targets must meet the 24px minimum (measured min {min_h:.1})"
        );
    }

    // 2. The table row pitch, measured on the Row nodes' tops (A-2 made
    //    rows Row-role nodes). row_h is floored by INTERACTIVE_MIN_H.
    let mut ys: Vec<f32> = f
        .nodes
        .iter()
        .filter(|n| n.role == egui::Role::Row && n.name().is_some_and(|s| s.contains("(PID ")))
        .filter_map(|n| n.rect.map(|r| r[1]))
        .collect();
    ys.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let pitches: Vec<f32> = ys
        .windows(2)
        .map(|p| p[1] - p[0])
        .filter(|d| *d > 0.0 && *d < 60.0)
        .collect();
    assert!(
        !pitches.is_empty(),
        "expected process-table rows in the fixture"
    );
    let median = {
        let mut p = pitches.clone();
        p.sort_by(|a, b| a.partial_cmp(b).unwrap());
        p[p.len() / 2]
    };
    println!("2.5.8 process-table row pitch: {median:.1} px");
    assert!(
        (median - 27.0).abs() < 0.6,
        "pinned: the process row pitch is 27 px (measured {median:.1}: the \
         24px row_h floor plus strip item spacing)"
    );

    // 3. Label-role nodes under 24px: with the screen reader on, egui
    //    marks every label focusable and gives it a Click action, so
    //    plain readouts (disk/network rate and peak texts) appear here
    //    although the app never handles a click on them. They are not
    //    pointer targets. Pin their exact count so a new sub-24 label
    //    target cannot sneak in unmeasured: every interactive label
    //    (pane titles, table headers) is allocated at the 24px minimum
    //    above and measures 24.
    let small_labels: Vec<_> = click_rects
        .iter()
        .filter(|(role, rect)| role.starts_with("Label") && rect.height() < 24.0)
        .collect();
    for (role, rect) in &small_labels {
        println!("2.5.8 sub-24 label (readout, not a pointer target): {role} {rect:?}");
    }
    assert_eq!(
        small_labels.len(),
        22,
        "sub-24 label count moved; update A-12's numbers instead of widening the finding"
    );
}
