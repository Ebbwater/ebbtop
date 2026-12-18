//! btop-style painted widgets: line/area graphs and meters.

use egui::{Color32, Pos2, Rect, RichText, Sense, Stroke, Ui, Vec2, pos2, vec2};

// The palette used to live here as 19 `pub const Color32`. It is now a runtime
// value (`crate::theme::Palette`) read through the accessors below, so the
// theme can change without a rebuild. The default theme's values are pinned
// against the old literals by `theme::tests::default_palette_is_the_shipped_dark_literals`.

/// Height (points) of the bar's bottom rule: one logical pixel, painted
/// inside the bar's own last row so it costs the layout no height.
pub const BAR_RULE: f32 = 1.0;

/// Product name on the bar's leading edge. One place in the GUI: the
/// wordmark is a constant, never a source/hostname from the wire. The
/// window title (`ViewportCommand::Title`) keeps its own `EBBTOP <source>`
/// form and is not derived from this.
pub const BRAND: &str = "EbbTop";

/// Runtime palette accessors.
///
/// Every draw site reads its colour through `w::<name>()` instead of a
/// `const`, so switching the active theme repaints the next frame. Each one
/// is a `Copy` read of the active [`Palette`](crate::theme::Palette): the
/// accessor approach was chosen over threading `&Theme` through every `draw`
/// signature because it keeps the 140 existing sites mechanical and costs a
/// thread-local read per call, not a lock.
pub fn bg() -> Color32 {
    crate::theme::active().bg
}
/// Panel/window fill (`BOX`). Not `box`: that is a Rust keyword.
pub fn box_fill() -> Color32 {
    crate::theme::active().box_fill
}
pub fn line() -> Color32 {
    crate::theme::active().line
}
pub fn dim() -> Color32 {
    crate::theme::active().dim
}
pub fn text() -> Color32 {
    crate::theme::active().text
}
pub fn accent() -> Color32 {
    crate::theme::active().accent
}
pub fn ok() -> Color32 {
    crate::theme::active().ok
}
pub fn warn() -> Color32 {
    crate::theme::active().warn
}
pub fn bad() -> Color32 {
    crate::theme::active().bad
}
pub fn rx() -> Color32 {
    crate::theme::active().rx
}
pub fn tx() -> Color32 {
    crate::theme::active().tx
}
pub fn cpu() -> Color32 {
    crate::theme::active().cpu
}
pub fn mem() -> Color32 {
    crate::theme::active().mem
}
pub fn gpu() -> Color32 {
    crate::theme::active().gpu
}
pub fn disk() -> Color32 {
    crate::theme::active().disk
}
/// Every cell of a selected row paints this instead of its usual colour. The
/// selection fill itself comes from `Visuals::selection.bg_fill` (set by
/// `app::apply_style` from the same palette), so there is no accessor for it.
pub fn selection_text() -> Color32 {
    crate::theme::active().selection_text
}
/// Top-bar fill, derived from the active palette's panel and border.
pub fn bar() -> Color32 {
    crate::theme::active().bar()
}
/// The bar's one-pixel bottom rule, derived from the active palette.
pub fn bar_rule_color() -> Color32 {
    crate::theme::active().bar_rule()
}

/// Colour blend, re-exported so the widget tests can keep asserting the bar
/// derivations against it. Test-only now that the graph lines take their
/// direction from the palette.
#[cfg(test)]
pub use crate::theme::lerp;

/// Green -> amber -> red as `frac` goes 0 -> 1 (btop's default gradient), from
/// the active palette's own `ok`/`warn`/`bad` stops.
pub fn heat(frac: f32) -> Color32 {
    crate::theme::active().heat(frac)
}

/// btop-like line + area graph, newest sample at the right edge. `slots`
/// spans the width so the time scale is fixed whatever the number of
/// samples held. Missing samples at the left stay empty. `color` None
/// uses `heat` per-point. Area is a translucent wash (grid shows
/// through), the value polyline is the bright top edge btop draws.
/// Hover paints a crosshair + value readout (allocation only while
/// hovered, plus one point Vec per graph — measured in `frame_cost`).
pub fn graph_with_gaps(
    ui: &mut Ui,
    vals: &[f64],
    slots: usize,
    max: f64,
    height: f32,
    color: Option<Color32>,
    gaps: &[(usize, usize)],
) -> Rect {
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), height), Sense::hover());
    let p = ui.painter_at(rect);
    p.rect_filled(rect, 2.0, bg());
    // 80/90% thresholds (phase 1) replace the old 25/75 grid; 50% stays.
    for f in [0.5f32, 0.8, 0.9] {
        let y = rect.bottom() - rect.height() * f;
        p.line_segment(
            [pos2(rect.left(), y), pos2(rect.right(), y)],
            Stroke::new(1.0, line()),
        );
    }
    let slots = slots.max(2);
    let w = rect.width() / slots as f32;
    // Gap bands are drawn over the grid and under the data, so an outage is
    // a hatched interval rather than a straight line joining two samples.
    for &(start, end) in gaps {
        let a = start.min(slots);
        let b = end.min(slots).max(a);
        if a == b {
            continue;
        }
        let band = Rect::from_min_max(
            pos2(rect.left() + a as f32 * w, rect.top()),
            pos2(rect.left() + b as f32 * w, rect.bottom()),
        );
        let shade = Color32::from_rgba_unmultiplied(warn().r(), warn().g(), warn().b(), 26);
        let hatch = Color32::from_rgba_unmultiplied(warn().r(), warn().g(), warn().b(), 70);
        p.rect_filled(band, 0.0, shade);
        let mut x = band.left();
        while x < band.right() {
            let x1 = (x + band.height() * 0.25).min(band.right());
            p.line_segment(
                [pos2(x, band.bottom()), pos2(x1, band.top())],
                Stroke::new(1.0, hatch),
            );
            x += 7.0;
        }
    }
    let n = vals.len().min(slots);
    let max = if max > 0.0 { max } else { 1.0 };
    for (k, v) in vals[vals.len() - n..].iter().enumerate() {
        let frac = (*v / max).clamp(0.0, 1.0) as f32;
        if frac <= 0.0 {
            continue;
        }
        let slot = slots - n + k;
        let x0 = rect.left() + slot as f32 * w;
        let top = rect.bottom() - rect.height() * frac;
        let c = color.unwrap_or_else(|| heat(frac));
        // Translucent wash, not a solid bar: overdraw joins columns and
        // lets the threshold grid show through, like btop's shaded area.
        let wash = Color32::from_rgba_unmultiplied(c.r(), c.g(), c.b(), 78);
        p.rect_filled(
            Rect::from_min_max(pos2(x0, top), pos2(x0 + w + 0.6, rect.bottom())),
            0.0,
            wash,
        );
    }
    if n > 1 {
        let pal = crate::theme::active();
        if let Some(solid) = color {
            // The direction is the palette's: white on a dark page, `text` on a
            // light one, where lightening an already-dark hue leaves the line at
            // 2.38:1 against the page (issue #49).
            let bright = pal.graph_line(solid, 0.45);
            let mut pts = Vec::with_capacity(n);
            for (k, v) in vals[vals.len() - n..].iter().enumerate() {
                let frac = (*v / max).clamp(0.0, 1.0) as f32;
                let slot = slots - n + k;
                let cx = rect.left() + (slot as f32 + 0.5) * w;
                pts.push(pos2(cx, rect.bottom() - rect.height() * frac));
            }
            p.add(egui::Shape::line(pts, Stroke::new(1.5, bright)));
        } else {
            let mut prev: Option<Pos2> = None;
            for (k, v) in vals[vals.len() - n..].iter().enumerate() {
                let frac = (*v / max).clamp(0.0, 1.0) as f32;
                let slot = slots - n + k;
                let cx = rect.left() + (slot as f32 + 0.5) * w;
                let cur = pos2(cx, rect.bottom() - rect.height() * frac);
                let bright = pal.graph_line(heat(frac), 0.35);
                if let Some(p0) = prev {
                    p.line_segment([p0, cur], Stroke::new(1.5, bright));
                }
                prev = Some(cur);
            }
        }
    }
    if resp.hovered()
        && n > 0
        && let Some(ptr) = resp.interact_pointer_pos()
        && rect.contains(ptr)
        && w > 0.0
    {
        let slot = (((ptr.x - rect.left()) / w).floor() as usize).min(slots - 1);
        if slot >= slots - n {
            let k = slot - (slots - n);
            let v = vals[vals.len() - n + k];
            let x = rect.left() + (slot as f32 + 0.5) * w;
            p.line_segment(
                [pos2(x, rect.top()), pos2(x, rect.bottom())],
                Stroke::new(1.0, accent()),
            );
            let font = egui::TextStyle::Monospace.resolve(ui.style());
            let txt = if max == 100.0 {
                format!("{v:.1}%")
            } else {
                format!("{v:.0}")
            };
            let galley = p.layout_no_wrap(txt, font, text());
            let pos = pos2(
                (x + 4.0).min((rect.right() - galley.size().x - 4.0).max(rect.left() + 2.0)),
                rect.top() + 2.0,
            );
            p.rect_filled(
                Rect::from_min_size(pos - vec2(2.0, 1.0), galley.size() + vec2(4.0, 2.0)),
                2.0,
                bg(),
            );
            p.galley(pos, galley, text());
        }
    }
    rect
}

/// Attach a Label node carrying `text` to a painted rect's response, so
/// widgets that paint with `painter.galley` (which never creates an
/// AccessKit node) still expose their words to a screen reader. Bounds
/// mirror `Response::fill_accesskit_node_common`; hover-sensed painted
/// widgets are not focusable or clickable, so no actions are added.
pub fn paint_accesskit_label(ui: &Ui, id: egui::Id, rect: Rect, text: String) {
    ui.ctx().accesskit_node_builder(id, |node| {
        node.set_role(egui::accesskit::Role::Label);
        // egui's own Label-role nodes carry their text as the value
        // (Response::fill_accesskit_node_from_widget_info); mirror that.
        node.set_value(text);
        node.set_language(crate::l10n::Locale::active().id());
        node.set_bounds(egui::accesskit::Rect {
            x0: rect.min.x.into(),
            y0: rect.min.y.into(),
            x1: rect.max.x.into(),
            y1: rect.max.y.into(),
        });
    });
}

/// Allocate a full-width clickable row at least
/// [`crate::theme::INTERACTIVE_MIN_H`] high and return a child `Ui`
/// filling it, vertically centred. Click targets built on this row
/// (pane titles, table headers) meet the 24px minimum (A-12) while
/// their painted text keeps its own height inside the allocation.
pub fn min_height_row(ui: &mut Ui, width: f32) -> (Rect, egui::Response, Ui) {
    let (rect, resp) =
        ui.allocate_exact_size(vec2(width, crate::theme::INTERACTIVE_MIN_H), Sense::click());
    let child = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(rect)
            .layout(egui::Layout::left_to_right(egui::Align::Center)),
    );
    (rect, resp, child)
}

/// Horizontal meter with left label and right text, e.g. "Used [#####   ] 12.3 GiB".
pub fn meter(ui: &mut Ui, label: &str, frac: f32, right: &str, color: Option<Color32>) {
    meter_impl(ui, label, frac, right, color, None);
}

/// `meter` with an explanation attached on hover. As with
/// [`panel_with_note`], the note rides the meter as hover text, which also
/// becomes its AccessKit description, so the visible label/value stay short.
pub fn meter_with_hover(
    ui: &mut Ui,
    label: &str,
    frac: f32,
    right: &str,
    color: Option<Color32>,
    hover: Option<&str>,
) {
    meter_impl(ui, label, frac, right, color, hover);
}

fn meter_impl(
    ui: &mut Ui,
    label: &str,
    frac: f32,
    right: &str,
    color: Option<Color32>,
    hover: Option<&str>,
) {
    let h = ui.text_style_height(&egui::TextStyle::Monospace) + 4.0;
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), h), Sense::hover());
    let p = ui.painter_at(rect);
    let font = egui::TextStyle::Monospace.resolve(ui.style());
    // Measure both texts first; the bar takes what is left between them.
    let lg = p.layout_no_wrap(label.to_string(), font.clone(), dim());
    let rg = p.layout_no_wrap(right.to_string(), font, text());
    let label_w = (lg.size().x + 6.0).max(30.0);
    let right_w = rg.size().x + 6.0;
    let bar = Rect::from_min_max(
        Pos2::new(rect.left() + label_w, rect.top() + 3.0),
        Pos2::new(
            (rect.right() - right_w).max(rect.left() + label_w + 10.0),
            rect.bottom() - 3.0,
        ),
    );
    p.rect_filled(bar, 2.0, bg());
    let f = frac.clamp(0.0, 1.0);
    if f > 0.0 {
        let fill = Rect::from_min_size(bar.min, Vec2::new(bar.width() * f, bar.height()));
        p.rect_filled(fill, 2.0, color.unwrap_or_else(|| heat(f)));
    }
    let ly = rect.center().y - lg.size().y / 2.0;
    p.galley(pos2(rect.left(), ly), lg, dim());
    p.galley(pos2(rect.right() - rg.size().x, ly), rg, text());
    // The painted words are the reading: expose label and value as one
    // named node ("Used: 12.0 GiB / 32.0 GiB") or the pane is silent (A-1).
    let name = if label.is_empty() {
        right.to_string()
    } else if right.is_empty() {
        label.to_string()
    } else {
        format!("{label}: {right}")
    };
    paint_accesskit_label(ui, resp.id, rect, name);
    // An attached explanation rides the hover-sensed meter as hover text,
    // which also becomes its AccessKit description (see `panel_with_note`).
    if let Some(h) = hover.map(str::trim).filter(|h| !h.is_empty()) {
        let _ = resp.on_hover_text(h);
    }
}

/// Short form of a GPU name: the body rows and the panel header both drop
/// the "NVIDIA " vendor prefix, so one model never reads two ways.
pub fn short_gpu_name(name: &str) -> &str {
    name.strip_prefix("NVIDIA ").unwrap_or(name)
}

/// Point size added to [`egui::TextStyle::Body`] for a panel title. Body
/// text is 13 pt, so a title renders at 15 pt: the heading line box is
/// taller than any body line in the same frame, which is what makes a
/// section boundary visible at a glance
/// (`panel_titles_render_larger_than_body_text`).
pub const TITLE_STEP: f32 = 2.0;

/// Extra letter tracking (points) on the title run. Tracking widens the
/// wordmark without touching glyph height, so it reads as a heading without
/// growing the header row any further.
pub const TITLE_TRACKING: f32 = 0.5;

/// Height (points) of the rule drawn under the title row: a `LINE` hairline
/// with an `ACCENT` hairline on top. Painted into the 2 px gap the header
/// already left, so the section rule costs the layout nothing.
pub const TITLE_RULE: f32 = 2.0;

/// The title font: body family, one step larger. Kept a function of the
/// body style so a theme change moves both together.
pub fn title_font(style: &egui::Style) -> egui::FontId {
    let body = egui::TextStyle::Body.resolve(style);
    egui::FontId::new(body.size + TITLE_STEP, body.family)
}

/// Titled box with btop-like border. Title is proportional and one step
/// larger than body text, with an accent rule under it (phase 1);
/// numbers inside stay monospace. Clicking the title collapses/expands
/// (`open` false = collapsed, content is skipped so frame cost drops
/// and siblings reflow). Arrow is ASCII (proportional lacks ▼/▶).
pub fn panel(ui: &mut Ui, title: &str, open: &mut bool, add: impl FnOnce(&mut Ui)) {
    let _ = panel_full(ui, title, None, None, open, None, add);
}

/// `panel` with an explanation attached to the title line.
///
/// The note is NOT drawn into the title: a long second clause grows the
/// header and, on a centred pane, runs under a floating Settings window at
/// 960 px (the a11y render test counts that as colliding text). It instead
/// rides the title label as hover text, which also sets the AccessKit
/// description, so a pointer and a screen reader both get it while the header
/// keeps its width.
pub fn panel_with_note(
    ui: &mut Ui,
    title: &str,
    note: &str,
    open: &mut bool,
    add: impl FnOnce(&mut Ui),
) {
    let _ = panel_full(ui, title, None, Some(note), open, None, add);
}

/// What a module header's actions menu asked for. The panel widget only
/// reports it: the caller owns the persisted module list and applies it, so the
/// widget never needs to know which instance it is drawing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModuleAction {
    MoveUp,
    MoveDown,
    Remove,
}

/// The four labels a module header's actions control needs, so the widget stays
/// free of localization: the dashboard passes `l10n::text` results.
pub struct ModuleMenuLabels<'a> {
    /// Name of the control itself (the menu button's text and AccessKit name).
    pub actions: &'a str,
    pub up: &'a str,
    pub down: &'a str,
    pub remove: &'a str,
}

/// `panel` plus the hardware model on the title line and a named actions
/// control: Move up,
/// Move down and Remove for one dashboard module.
///
/// `salt` must be unique per instance (the dashboard passes the module id):
/// without it two modules of one kind would share the menu's widget id and its
/// open state. The control is a `menu_button`, so it is a named, Tab-reachable
/// stop operable with Space/Enter, and the header's own click still toggles
/// collapse because the control only occupies its own slice of the row.
pub fn panel_module(
    ui: &mut Ui,
    title: &str,
    model: Option<&str>,
    open: &mut bool,
    salt: egui::Id,
    labels: &ModuleMenuLabels<'_>,
    add: impl FnOnce(&mut Ui),
) -> Option<ModuleAction> {
    panel_full(ui, title, model, None, open, Some((salt, labels)), add)
}

/// Width reserved for a module header's actions control. Fits the widest label
/// the three locales use ("Actions") at the title font, and leaves the title
/// truncated (not wrapped) on a narrow pane.
const MODULE_ACTION_W: f32 = 78.0;

fn panel_full(
    ui: &mut Ui,
    title: &str,
    model: Option<&str>,
    note: Option<&str>,
    open: &mut bool,
    actions: Option<(egui::Id, &ModuleMenuLabels<'_>)>,
    add: impl FnOnce(&mut Ui),
) -> Option<ModuleAction> {
    let mut action: Option<ModuleAction> = None;
    egui::Frame::new()
        .fill(box_fill())
        .stroke(Stroke::new(1.0, line()))
        .corner_radius(4.0)
        .inner_margin(8.0)
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            let arrow = if *open { "v " } else { "> " };
            let font = title_font(ui.style());
            let fmt = |color: Color32| egui::text::TextFormat {
                font_id: font.clone(),
                color,
                extra_letter_spacing: TITLE_TRACKING,
                ..Default::default()
            };
            let mut job = egui::text::LayoutJob::default();
            job.append(&format!("{arrow}{title}"), 0.0, fmt(accent()));
            if let Some(m) = model.map(str::trim).filter(|m| !m.is_empty()) {
                job.append(" · ", 0.0, fmt(line()));
                job.append(m, 0.0, fmt(dim()));
            }
            // Clickable label (not selectable_label): the whole header line is
            // one hit target, and `sense(click)` still gives the pointer cursor.
            // The allocation is floored to the 24px pointer minimum (A-12);
            // the painted text keeps its own height inside it.
            let job_text: String = job
                .sections
                .iter()
                .map(|s| &job.text[s.byte_range.start.0..s.byte_range.end.0])
                .collect();
            let header_w = ui.available_width();
            let btn_w = if actions.is_some() {
                MODULE_ACTION_W
            } else {
                0.0
            };
            // The header's own hit target stops where the actions control
            // starts: two overlapping click senses in one row would let a click
            // on the menu also collapse the module.
            let (rect, resp, _child) = min_height_row(ui, (header_w - btn_w).max(40.0));
            // The title owns everything but the actions control's slice, so a
            // long model truncates instead of running underneath the button.
            let label_rect = rect;
            let mut job = job;
            job.wrap.max_width = label_rect.width();
            job.wrap.max_rows = 1;
            let galley = ui.painter().layout_job(job);
            // egui's Label passes white as the galley fallback when
            // focused and the style text colour otherwise; mirror that
            // so focus remains visible (A-7 pin reads the fallback).
            let fallback = if resp.has_focus() {
                egui::Color32::WHITE
            } else {
                text()
            };
            ui.painter_at(label_rect).galley(
                egui::pos2(
                    label_rect.left(),
                    label_rect.center().y - galley.size().y / 2.0,
                ),
                galley,
                fallback,
            );
            paint_accesskit_label(ui, resp.id, label_rect, job_text);
            let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
            // An attached explanation rides the header as hover text, which
            // also becomes its AccessKit description (see `panel_with_note`).
            let resp = match note.map(str::trim).filter(|n| !n.is_empty()) {
                Some(n) => resp.on_hover_text(n),
                None => resp,
            };
            if resp.clicked() {
                *open = !*open;
            }
            // The per-module actions control: a named menu button on the title
            // row's last slice. It is a real Tab stop (so a keyboard user can
            // move or remove a module), it carries the instance's own id salt
            // (so two modules of one kind never share the menu), and it sits
            // outside the header's hit rect so the header click still toggles
            // collapse.
            if let Some((salt, labels)) = actions {
                let btn_rect = egui::Rect::from_min_size(
                    egui::pos2(rect.max.x, rect.min.y),
                    egui::vec2(header_w - rect.width(), rect.height()),
                );
                let mut bar = ui.new_child(
                    egui::UiBuilder::new()
                        .max_rect(btn_rect)
                        .layout(egui::Layout::right_to_left(egui::Align::Center)),
                );
                bar.push_id(salt, |ui| {
                    ui.menu_button(egui::RichText::new(labels.actions).monospace(), |ui| {
                        if ui.button(labels.up).clicked() {
                            action = Some(ModuleAction::MoveUp);
                            ui.close();
                        }
                        if ui.button(labels.down).clicked() {
                            action = Some(ModuleAction::MoveDown);
                            ui.close();
                        }
                        if ui.button(labels.remove).clicked() {
                            action = Some(ModuleAction::Remove);
                            ui.close();
                        }
                    });
                });
            }
            // Accent rule under the title: a section boundary that survives
            // colour blindness and a monochrome screenshot (weight cannot —
            // the bundled family ships one weight). It spans the panel, not
            // the label, so a short title rules off the whole section. Painted
            // into the 2 px gap the header already left, so it costs no height.
            let line_rect = egui::Rect::from_min_size(
                egui::pos2(resp.rect.left(), resp.rect.bottom()),
                egui::vec2(ui.available_width(), TITLE_RULE),
            );
            ui.painter().rect_filled(line_rect, 0.0, line());
            // Focused, the accent hairline takes the full rule height:
            // the cue is thickness, not colour alone (A-7).
            let accent_h = if resp.has_focus() { TITLE_RULE } else { 1.0 };
            ui.painter().rect_filled(
                egui::Rect::from_min_size(line_rect.min, egui::vec2(line_rect.width(), accent_h)),
                0.0,
                accent(),
            );
            if *open {
                add(ui);
            }
            if resp.gained_focus() {
                // Keyboard recovery (A-5): tabbing to this pane scrolls
                // it into view in the enclosing scroll area, clipped
                // meter values included, instead of leaving them
                // wheel-only. One-shot on gained focus, so wheel
                // scrolling away from a focused pane is not fought.
                let content_rect = ui.min_rect();
                ui.scroll_to_rect(content_rect, None);
            }
        });
    action
}

/// Inline CPU% cell: translucent heat bar behind monospace text.
/// One extra rect per *visible* row only; no per-frame Vec allocation.
pub fn cpu_bar_cell(ui: &mut Ui, frac: f32, label: &str) {
    let h = ui.text_style_height(&egui::TextStyle::Monospace);
    let w = ui.available_width();
    if w <= 0.0 {
        return;
    }
    let (rect, resp) = ui.allocate_exact_size(vec2(w, h), Sense::hover());
    let p = ui.painter_at(rect);
    p.rect_filled(rect, 2.0, bg());
    let f = frac.clamp(0.0, 1.0);
    if f > 0.005 {
        let base = heat(f);
        let wash = Color32::from_rgba_unmultiplied(base.r(), base.g(), base.b(), 42);
        let fill = Rect::from_min_size(rect.min, Vec2::new(rect.width() * f, rect.height()));
        p.rect_filled(fill, 2.0, wash);
    }
    let font = egui::TextStyle::Monospace.resolve(ui.style());
    let galley = p.layout_no_wrap(label.to_string(), font, text());
    let pos = pos2(
        rect.right() - galley.size().x,
        rect.center().y - galley.size().y / 2.0,
    );
    p.galley(pos, galley, text());
    // Expose the painted percentage as a named node or the cell is
    // silent to a screen reader (A-1).
    paint_accesskit_label(ui, resp.id, rect, label.to_string());
}

/// Which second line the guidance draws for `url`: a `wss://` address takes
/// `NetNoteWss` (monitoring cannot use it), anything else is the plain-`ws://`
/// case, where the reader is told what a VPN/tailnet protects and what a shared
/// LAN exposes. Split out from the drawing so the choice is testable without a
/// frame, and so no surface can pick a different rule.
pub fn network_note_address_key(url: &str) -> crate::l10n::Key {
    if url.trim().to_ascii_lowercase().starts_with("wss://") {
        crate::l10n::Key::NetNoteWss
    } else {
        crate::l10n::Key::NetNotePrivate
    }
}

/// Connection-time network guidance, drawn identically on every surface that
/// takes a credential: the wizard (once, above both entry routes), Settings >
/// Sources (once under the manual add row and once under the pairing address,
/// because those are separate fields) and Settings > Connection. Both the
/// pairing-code path and the manual-token path send the same secret the same
/// way, so the wording is one function and cannot drift between them.
///
/// `url` decides the second line and nothing else. A `wss://` address cannot be
/// monitored by this build — `ebbtop-core` builds `tokio-tungstenite` with its
/// default `connect`/`handshake` features only, so there is no TLS backend and
/// the connect fails with `TlsFeatureNotEnabled` — so that line says so and
/// names the one hop that does speak TLS: pairing, an `https://` request through
/// `reqwest` with rustls. Every other address gets the statement that a
/// VPN/tailnet tunnel protects the traffic while a shared LAN exposes the token
/// and the pairing code — the app cannot observe which one it is on, so it
/// names both and lets the reader match their own network. Never phrased as a
/// reassurance: the shipped transport is plain `ws://` and says so.
pub fn network_note(ui: &mut Ui, locale: crate::l10n::Locale, url: &str) {
    use crate::l10n::{self, Key};
    let key = network_note_address_key(url);
    ui.add_space(2.0);
    ui.add(
        egui::Label::new(
            RichText::new(l10n::text(locale, Key::NetNoteTransport))
                .small()
                .color(dim()),
        )
        .wrap(),
    );
    ui.add(egui::Label::new(RichText::new(l10n::text(locale, key)).small().color(dim())).wrap());
}

/// One classified failure, drawn the same way on every surface (E4): the
/// class as a red headline, one concrete next action, then the scrubbed
/// detail in monospace. Callers pass an already-classified, already-scrubbed
/// triple (`client::Diagnosis`, `pairing::PairError`); this only draws, so a
/// new failure source cannot invent its own styling or forget the action.
pub fn error_block(
    ui: &mut Ui,
    locale: crate::l10n::Locale,
    headline: &str,
    next_action: &str,
    detail: &str,
) {
    ui.add_space(4.0);
    ui.label(RichText::new(headline).strong().color(bad()));
    ui.add(egui::Label::new(RichText::new(next_action).small().color(text())).wrap());
    ui.add(
        egui::Label::new(
            RichText::new(crate::l10n::fmt(
                locale,
                crate::l10n::Key::DetailPrefix,
                &[detail],
            ))
            .small()
            .monospace()
            .color(dim()),
        )
        .wrap(),
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::{self, Palette};

    #[test]
    fn heat_endpoints() {
        // The default theme's stops, then the same assertion per shipped theme
        // so a palette cannot silently invert the gradient.
        theme::set_active(theme::DARK, false);
        assert_eq!(heat(0.0), theme::DARK.ok);
        assert_eq!(heat(0.5), theme::DARK.warn);
        assert_eq!(heat(1.0), theme::DARK.bad);
        assert_eq!(heat(7.0), theme::DARK.bad);
        for b in theme::BUILTIN {
            theme::set_active(b.palette, b.id == "light");
            assert_eq!(heat(0.0), b.palette.ok, "{}", b.id);
            assert_eq!(heat(0.5), b.palette.warn, "{}", b.id);
            assert_eq!(heat(1.0), b.palette.bad, "{}", b.id);
        }
        theme::set_active(theme::DARK, false);
    }

    /// A gap band is painted as a shaded interval plus diagonal hatching,
    /// while the plain graph paints no hatch at all.
    #[test]
    fn gap_bands_paint_hatching() {
        let hatch = Color32::from_rgba_unmultiplied(warn().r(), warn().g(), warn().b(), 70);
        let count = |shapes: &[egui::epaint::ClippedShape]| -> usize {
            fn walk(s: &egui::Shape, hatch: Color32, n: &mut usize) {
                match s {
                    egui::Shape::Vec(v) => v.iter().for_each(|x| walk(x, hatch, n)),
                    egui::Shape::LineSegment { stroke, .. } if stroke.color == hatch => *n += 1,
                    _ => {}
                }
            }
            let mut n = 0;
            shapes.iter().for_each(|c| walk(&c.shape, hatch, &mut n));
            n
        };
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::pos2(0.0, 0.0),
                egui::vec2(320.0, 100.0),
            )),
            ..Default::default()
        };
        let mut gapped = egui::Context::default().run_ui(input.clone(), |ui| {
            graph_with_gaps(
                ui,
                &[10.0, 20.0, 30.0, 40.0],
                4,
                100.0,
                40.0,
                Some(cpu()),
                &[(1, 3)],
            );
        });
        gapped.textures_delta.clear();
        let mut plain = egui::Context::default().run_ui(input, |ui| {
            graph_with_gaps(
                ui,
                &[10.0, 20.0, 30.0, 40.0],
                4,
                100.0,
                40.0,
                Some(cpu()),
                &[],
            );
        });
        plain.textures_delta.clear();
        assert!(count(&gapped.shapes) > 0, "gap band must hatch");
        assert_eq!(count(&plain.shapes), 0, "plain graph must stay clean");
    }

    /// The bar's colours are derived from the palette, not new hues: the fill
    /// is `BOX` lifted toward `LINE`, the rule is `ACCENT` pulled back toward
    /// `LINE`, and neither is the page fill. Asserted for every shipped theme,
    /// because a theme that hardcoded a bar would go dark on a light page.
    #[test]
    fn bar_colors_derive_from_the_palette() {
        theme::set_active(theme::DARK, false);
        assert_eq!(
            bar(),
            lerp(box_fill(), line(), 0.35),
            "bar fill must be BOX lifted toward LINE"
        );
        assert_eq!(
            bar_rule_color(),
            lerp(line(), accent(), 0.30),
            "bar rule must be ACCENT pulled toward LINE"
        );
        assert_ne!(bar(), bg(), "the bar must not be the page fill");
        assert_ne!(
            bar(),
            box_fill(),
            "the bar must read as its own surface, not a panel"
        );
        assert_eq!(BAR_RULE, 1.0, "the bottom rule is one pixel");
        assert!(
            !BRAND.is_empty() && BRAND.len() <= 8,
            "wordmark stays short: {BRAND}"
        );
        for b in theme::BUILTIN {
            theme::set_active(b.palette, b.id == "light");
            assert_eq!(bar(), b.palette.bar(), "{}", b.id);
            assert_eq!(bar_rule_color(), b.palette.bar_rule(), "{}", b.id);
            assert_ne!(bar(), bg(), "{}: bar must differ from the page", b.id);
        }
        theme::set_active(theme::DARK, false);
    }

    // ---------------------------------------------------------- WCAG 2.2 ---
    // Contrast is measured, not eyeballed: these tests compute the WCAG 2.2
    // relative-luminance ratio for every foreground/background pair the app
    // actually paints, and pin the numbers **per shipped theme** so a palette
    // edit cannot slip a pair below AA unnoticed. The table for `dark` is the
    // pre-theme audit verbatim, so the default theme is proven unchanged; each
    // other theme carries its own re-derived numbers and its own gaps.
    // Findings A-6/A-4 are the pairs that fail in `dark`; they are asserted as
    // failures *for that theme* and flip where a theme fixes them.

    /// WCAG 2.2 relative luminance (sRGB, per channel de-gamma).
    fn luminance(c: Color32) -> f64 {
        fn channel(v: u8) -> f64 {
            let c = v as f64 / 255.0;
            if c <= 0.04045 {
                c / 12.92
            } else {
                ((c + 0.055) / 1.055).powf(2.4)
            }
        }
        0.2126 * channel(c.r()) + 0.7152 * channel(c.g()) + 0.0722 * channel(c.b())
    }

    /// WCAG 2.2 contrast ratio, 1.0 .. 21.0.
    fn contrast(a: Color32, b: Color32) -> f64 {
        let (la, lb) = (luminance(a), luminance(b));
        (la.max(lb) + 0.05) / (la.min(lb) + 0.05)
    }

    /// `fg` at `alpha` over an opaque `bg`, the way egui's `disabled_alpha`
    /// and the translucent meter washes composite.
    fn over(fg: Color32, bg: Color32, alpha: f32) -> Color32 {
        let mix = |f: u8, b: u8| (f as f32 * alpha + b as f32 * (1.0 - alpha)).round() as u8;
        Color32::from_rgb(
            mix(fg.r(), bg.r()),
            mix(fg.g(), bg.g()),
            mix(fg.b(), bg.b()),
        )
    }

    /// Assert a measured ratio equals the audited value (2 decimal places).
    fn pin(what: &str, got: f64, want: f64) {
        assert!(
            (got - want).abs() < 0.02,
            "{what}: measured {got:.2}:1, the audit recorded {want:.2}:1 — re-measure and update the report"
        );
    }

    /// Style a context with one palette through the app's own path, so these
    /// tests measure the `Visuals` the window actually uses.
    fn styled(p: Palette, light: bool) -> egui::Visuals {
        theme::set_active(p, light);
        let ctx = egui::Context::default();
        crate::app::apply_style(&ctx, &p, false);
        ctx.global_style().visuals.clone()
    }

    /// The connection-time guidance picks its second line from the address
    /// alone: `wss://` is the unsupported-monitoring case, and everything else
    /// is the plain-`ws://` case that must warn about a shared LAN. Case and
    /// surrounding whitespace (a pasted address) must not flip it, and an
    /// empty field falls back to the plain case — the shipped transport —
    /// never to a claim the build cannot keep.
    #[test]
    fn network_note_picks_its_second_line_from_the_address() {
        use crate::l10n::Key;
        for wss in ["wss://h:1/ws", "  WSS://H:1/ws ", "wss://h"] {
            assert_eq!(network_note_address_key(wss), Key::NetNoteWss, "{wss:?}");
        }
        for plain in [
            "",
            "h",
            "h:45976",
            "ws://h:45976/ws",
            "  ws://h ",
            "http://h",
            "wssx://h",
        ] {
            assert_eq!(
                network_note_address_key(plain),
                Key::NetNotePrivate,
                "{plain:?} must take the VPN/shared-LAN line"
            );
        }
        // Regression for the shipped lie: the wss:// line promised that "your
        // own TLS endpoint encrypts the traffic", but ebbtop-core builds
        // tokio-tungstenite with no TLS feature, so a wss:// monitor socket
        // fails outright (`TlsFeatureNotEnabled`). The line must say monitoring
        // is unsupported and point at the one hop that really is TLS: pairing.
        let w = crate::l10n::text(crate::l10n::Locale::English, Key::NetNoteWss);
        assert!(w.contains("not supported"), "must not read as working: {w}");
        assert!(
            w.contains("no TLS feature"),
            "must name the missing feature: {w}"
        );
        assert!(
            w.contains("https://"),
            "must name the https pairing hop: {w}"
        );
        assert!(
            !w.contains("encrypts the traffic"),
            "must not promise encryption the client cannot do: {w}"
        );
    }

    /// The guidance paints two lines and paints them in every locale, on the
    /// same audited `dim`-on-panel pair the rest of the secondary text uses
    /// (so it introduces no new contrast claim), and the plain-`ws://` line
    /// says both "VPN or tailnet" and "shared LAN" — the app cannot observe
    /// which network it is on, so both readings have to be present.
    #[test]
    fn network_note_draws_two_lines_in_every_locale() {
        use crate::l10n::{self, Key, Locale};
        for loc in Locale::ALL {
            for (url, want) in [
                ("ws://h:45976/ws", Key::NetNotePrivate),
                ("wss://h", Key::NetNoteWss),
            ] {
                let input = egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(560.0, 200.0),
                    )),
                    ..Default::default()
                };
                let mut out = egui::Context::default().run_ui(input, |ui| {
                    network_note(ui, loc, url);
                });
                out.textures_delta.clear();
                let painted = |shapes: &[egui::epaint::ClippedShape]| -> Vec<String> {
                    fn walk(s: &egui::Shape, out: &mut Vec<String>) {
                        match s {
                            egui::Shape::Text(t) => out.push(t.galley.text().to_string()),
                            egui::Shape::Vec(v) => v.iter().for_each(|x| walk(x, out)),
                            _ => {}
                        }
                    }
                    let mut o = vec![];
                    shapes.iter().for_each(|c| walk(&c.shape, &mut o));
                    o
                };
                let painted = painted(&out.shapes);
                assert!(
                    painted
                        .iter()
                        .any(|t| t == l10n::text(loc, Key::NetNoteTransport)),
                    "{loc}: transport line missing: {painted:?}"
                );
                assert!(
                    painted.iter().any(|t| t == l10n::text(loc, want)),
                    "{loc}/{url}: second line missing: {painted:?}"
                );
                assert_eq!(painted.len(), 2, "{loc}/{url}: {painted:?}");
            }
        }
        let en = l10n::text(Locale::English, Key::NetNotePrivate);
        for word in ["VPN", "tailnet", "shared LAN"] {
            assert!(en.contains(word), "the plain case must name {word:?}: {en}");
        }
        // The shipped transport is stated, never softened into a reassurance.
        let t = l10n::text(Locale::English, Key::NetNoteTransport);
        let lower = t.to_lowercase();
        assert!(t.contains("ws://") && lower.contains("no tls"), "{t}");

        // The guidance is `.small()`, so AA's 4.5:1 applies (not the 3:1 large
        // text allowance) and it paints `dim` on the window fill. That is the
        // already-audited "secondary text in a panel" pair — re-measure it per
        // shipped theme so a new paint site cannot ride on a stale number.
        for b in theme::BUILTIN {
            let got = contrast(b.palette.dim, b.palette.box_fill);
            assert!(
                got >= 4.5,
                "{}: the network note is {got:.2}:1 on the window fill, below AA",
                b.id
            );
        }
    }

    /// One text pair the GUI paints: (what, fg, bg, AA minimum).
    type Pair = (&'static str, Color32, Color32, f64);

    fn text_pairs(p: &Palette, v: &egui::Visuals) -> Vec<Pair> {
        vec![
            ("body text on the page", p.text, p.bg, 4.5),
            ("body text in a panel", p.text, p.box_fill, 4.5),
            ("body text in the status bar", p.text, p.bar(), 4.5),
            ("body text in a table row", p.text, v.faint_bg_color, 4.5),
            ("secondary text on the page", p.dim, p.bg, 4.5),
            ("secondary text in a panel", p.dim, p.box_fill, 4.5),
            (
                "pane titles and the wordmark in panels",
                p.accent,
                p.box_fill,
                3.0,
            ),
            ("pane titles in the status bar", p.accent, p.bar(), 3.0),
            ("LIVE badge", p.ok, p.bar(), 4.5),
            ("STALE / CONNECTING badge", p.warn, p.bar(), 4.5),
            ("DOWN badge", p.bad, p.bar(), 4.5),
            ("warnings in a panel", p.warn, p.box_fill, 4.5),
            ("errors in a panel", p.bad, p.box_fill, 4.5),
            ("errors on the page", p.bad, p.bg, 4.5),
            (
                "primary text on a selected row",
                p.selection_text,
                v.selection.bg_fill,
                4.5,
            ),
            (
                "button label",
                v.widgets.inactive.fg_stroke.color,
                v.widgets.inactive.weak_bg_fill,
                4.5,
            ),
            (
                "hovered button label",
                v.widgets.hovered.fg_stroke.color,
                v.widgets.hovered.weak_bg_fill,
                4.5,
            ),
            (
                "focused/active button label",
                v.widgets.active.fg_stroke.color,
                v.widgets.active.weak_bg_fill,
                4.5,
            ),
            (
                "non-interactive label in a window",
                v.widgets.noninteractive.fg_stroke.color,
                p.box_fill,
                4.5,
            ),
        ]
    }

    /// The pairs that can fall below AA, as a gap table per theme. A theme
    /// lists here only what it really fails; the same pairs are asserted to
    /// pass when a theme does not list them.
    fn gap_pairs(p: &Palette) -> [Pair; 4] {
        [
            ("secondary text in the status bar", p.dim, p.bar(), 4.5),
            ("secondary text in a striped row", p.dim, p.faint, 4.5),
            ("dim palette on a selected row", p.dim, p.selection, 4.5),
            (
                "accent palette on a selected row",
                p.accent,
                p.selection,
                4.5,
            ),
        ]
    }

    /// The audited ratio of every passing pair, per theme. `dark` is the
    /// pre-theme table unchanged; `light` and `contrast` are re-derived.
    fn recorded(id: &str) -> &'static [(&'static str, f64)] {
        match id {
            "dark" => &[
                ("body text on the page", 13.62),
                ("body text in a panel", 12.79),
                ("body text in the status bar", 11.70),
                ("body text in a table row", 12.01),
                ("secondary text on the page", 5.30),
                ("secondary text in a panel", 4.98),
                ("pane titles and the wordmark in panels", 7.61),
                ("pane titles in the status bar", 6.96),
                ("LIVE badge", 7.63),
                ("STALE / CONNECTING badge", 8.45),
                ("DOWN badge", 4.64),
                ("warnings in a panel", 9.23),
                ("errors in a panel", 5.07),
                ("errors on the page", 5.40),
                ("primary text on a selected row", 5.70),
                ("button label", 8.91),
                ("hovered button label", 9.51),
                ("focused/active button label", 14.74),
                ("non-interactive label in a window", 5.23),
            ],
            "light" => &[
                ("body text on the page", 16.75),
                ("body text in a panel", 18.15),
                ("body text in the status bar", 15.47),
                ("body text in a table row", 15.43),
                ("secondary text on the page", 6.49),
                ("secondary text in a panel", 7.03),
                ("pane titles and the wordmark in panels", 6.92),
                ("pane titles in the status bar", 5.90),
                ("LIVE badge", 5.66),
                ("STALE / CONNECTING badge", 5.90),
                ("DOWN badge", 6.46),
                ("warnings in a panel", 6.92),
                ("errors in a panel", 7.58),
                ("errors on the page", 7.00),
                ("primary text on a selected row", 6.69),
                ("button label", 8.84),
                ("hovered button label", 15.31),
                ("focused/active button label", 8.53),
                ("non-interactive label in a window", 8.06),
            ],
            "contrast" => &[
                ("body text on the page", 21.00),
                ("body text in a panel", 19.34),
                ("body text in the status bar", 15.99),
                ("body text in a table row", 17.48),
                ("secondary text on the page", 10.93),
                ("secondary text in a panel", 10.07),
                ("pane titles and the wordmark in panels", 11.20),
                ("pane titles in the status bar", 9.27),
                ("LIVE badge", 11.47),
                ("STALE / CONNECTING badge", 10.60),
                ("DOWN badge", 7.01),
                ("warnings in a panel", 12.82),
                ("errors in a panel", 8.47),
                ("errors on the page", 9.20),
                ("primary text on a selected row", 5.57),
                ("button label", 8.91),
                ("hovered button label", 9.51),
                ("focused/active button label", 14.74),
                ("non-interactive label in a window", 5.75),
            ],
            other => panic!("theme {other} ships without a pinned contrast table"),
        }
    }

    /// The audited gap ratios per theme: pairs pinned *below* AA on purpose.
    fn recorded_gaps(id: &str) -> &'static [(&'static str, f64)] {
        match id {
            // A-6 is closed on the default scheme (dim lightened, see the
            // audit); only the selected-row pairs remain gaps, and selected
            // cells paint selection_text there by design.
            "dark" => &[
                ("dim palette on a selected row", 1.61),
                ("accent palette on a selected row", 2.46),
            ],
            // The light and high-contrast schemes clear A-6 on both surfaces;
            // only the selected-row fill remains a gap, and selected cells
            // paint `selection_text` there by design.
            "light" => &[
                ("dim palette on a selected row", 1.05),
                ("accent palette on a selected row", 1.03),
            ],
            "contrast" => &[
                ("dim palette on a selected row", 2.90),
                ("accent palette on a selected row", 3.22),
            ],
            other => panic!("theme {other} ships without a pinned gap table"),
        }
    }

    #[test]
    fn wcag_aa_text_contrast_holds_for_every_shipped_theme() {
        for b in theme::BUILTIN {
            let p = b.palette;
            let v = styled(p, b.id == "light");
            let table = recorded(b.id);
            assert_eq!(
                table.len(),
                text_pairs(&p, &v).len(),
                "{}: the pinned table must cover every pair",
                b.id
            );
            for (what, fg, bg, min) in text_pairs(&p, &v) {
                let want = table
                    .iter()
                    .find(|(n, _)| *n == what)
                    .unwrap_or_else(|| panic!("{}: no pinned ratio for {what}", b.id))
                    .1;
                let got = contrast(fg, bg);
                pin(&format!("{} / {what}", b.id), got, want);
                assert!(
                    got >= min,
                    "{} / {what}: {got:.2}:1 is below AA {min}:1",
                    b.id
                );
            }
        }
        theme::set_active(theme::DARK, false);
    }

    /// The known failures stay pinned as failures, per theme. A pair a theme
    /// does not list is asserted to pass, so fixing a gap moves the row.
    #[test]
    fn wcag_aa_contrast_gaps_are_pinned_per_theme() {
        for b in theme::BUILTIN {
            let p = b.palette;
            let v = styled(p, b.id == "light");
            let gaps = recorded_gaps(b.id);
            for (what, fg, bg, _) in gap_pairs(&p) {
                let got = contrast(fg, bg);
                if let Some((_, want)) = gaps.iter().find(|(n, _)| *n == what) {
                    pin(&format!("{} / {what}", b.id), got, *want);
                    assert!(
                        got < 4.5,
                        "{} / {what}: {got:.2}:1 is pinned as a gap but now passes — move it to the passing table",
                        b.id
                    );
                } else {
                    assert!(
                        got >= 4.5,
                        "{} / {what}: {got:.2}:1 is an unrecorded gap; add it to the table",
                        b.id
                    );
                }
            }
            // The selected-row cue itself is the one pair the gap list cannot
            // absorb: it must clear the 1.4.11 non-text minimum.
            let sel = v.selection.bg_fill;
            assert_eq!(sel, p.selection, "{}", b.id);
            let sel_on_box = contrast(sel, p.box_fill);
            assert!(
                sel_on_box >= 3.0,
                "{}: selection fill against a panel {sel_on_box:.2}:1 is below 3:1",
                b.id
            );
            let text_on_sel = contrast(p.selection_text, sel);
            assert!(
                text_on_sel >= 4.5,
                "{}: selected-row text {text_on_sel:.2}:1 is below AA",
                b.id
            );
        }
        theme::set_active(theme::DARK, false);
    }

    /// Graph value polylines are a graphical object the user reads against the
    /// page, so 1.4.11's 3:1 floor applies to them per theme (issue #49). The
    /// direction is the palette's own: `dark` and `contrast` lift each series
    /// hue toward white, `light` pushes it toward the text colour. Measured on
    /// the two stops the app actually paints — the fixed-colour polyline at
    /// 45% and the per-point `heat()` polyline at 35% — against the page and
    /// the panel the graph sits on. `light` measured 2.38:1 before the
    /// direction existed; the pinned numbers below are the post-fix audit.
    #[test]
    fn wcag_non_text_contrast_for_graph_lines() {
        for b in theme::BUILTIN {
            let p = b.palette;
            let want_dir = match b.id {
                "light" => theme::GraphLine::TowardText,
                _ => theme::GraphLine::TowardWhite,
            };
            assert_eq!(p.graph_dir, want_dir, "{}: graph-line direction", b.id);
            let series = [
                ("cpu", p.cpu),
                ("mem", p.mem),
                ("gpu", p.gpu),
                ("disk", p.disk),
            ];
            for (name, hue) in series {
                for (t, what) in [(0.45, "fixed polyline"), (0.35, "heat polyline")] {
                    let line = p.graph_line(hue, t);
                    for (surface, surface_bg) in [("page", p.bg), ("panel", p.box_fill)] {
                        let r = contrast(line, surface_bg);
                        assert!(
                            r >= 3.0,
                            "{}: {name} {what} on the {surface}: {r:.2}:1 is below 3:1",
                            b.id
                        );
                    }
                }
            }
            // The pinned ratio per theme: the worst series hue against the page.
            let worst = series
                .iter()
                .map(|(_, hue)| contrast(p.graph_line(*hue, 0.45), p.bg))
                .fold(f64::MAX, f64::min);
            let want = match b.id {
                "dark" => 10.91,
                "light" => 10.19,
                "contrast" => 15.00,
                other => panic!("theme {other} ships without a pinned graph-line ratio"),
            };
            pin(
                &format!("{} / worst graph line on the page", b.id),
                worst,
                want,
            );
        }
        theme::set_active(theme::DARK, false);
    }

    /// 1.4.11 non-text contrast for the load bars: every stop of `heat()` is a
    /// graphical object the user must read against the page or a panel, and the
    /// value text on a CPU cell keeps AA over its translucent wash.
    #[test]
    fn wcag_non_text_contrast_for_load_bars() {
        for b in theme::BUILTIN {
            let p = b.palette;
            for (frac, name) in [
                (0.0, "green"),
                (0.25, "green-amber"),
                (0.5, "amber"),
                (0.75, "amber-red"),
                (1.0, "red"),
            ] {
                let c = p.heat(frac);
                for (surface, bg) in [("page", p.bg), ("panel", p.box_fill)] {
                    let r = contrast(c, bg);
                    assert!(
                        r >= 3.0,
                        "{}: load bar {name} on {surface}: {r:.2}:1 is below 3:1",
                        b.id
                    );
                }
            }
            // The CPU cell paints `TEXT` over a 42/255 wash of `heat()` on `BG`.
            for frac in [0.0f32, 0.3, 0.6, 1.0] {
                let wash = over(p.heat(frac), p.bg, 42.0 / 255.0);
                let r = contrast(p.text, wash);
                assert!(
                    r >= 4.5,
                    "{}: CPU cell text over a {frac} wash: {r:.2}:1 is below AA",
                    b.id
                );
            }
            // Decorative separators are exempt from 1.4.11, and stay decorative.
            assert!(
                contrast(p.line, p.bg) < 3.0,
                "{}: panel borders must stay quiet, not become UI indicators",
                b.id
            );
        }
    }

    /// Disabled controls are exempt from 1.4.3 (WCAG: "inactive user interface
    /// components have no contrast requirement"), and egui halves their alpha.
    /// Measured so the report can state the number instead of the exemption
    /// doing hidden work.
    #[test]
    fn wcag_disabled_text_is_exempt_but_measured() {
        for b in theme::BUILTIN {
            let p = b.palette;
            let v = styled(p, b.id == "light");
            let alpha = v.disabled_alpha;
            let fg = v.widgets.noninteractive.fg_stroke.color;
            let got = contrast(over(fg, p.box_fill, alpha), p.box_fill);
            let want = match b.id {
                "dark" => 2.28,
                "light" => 2.38,
                "contrast" => 2.29,
                _ => unreachable!(),
            };
            pin(
                &format!("{} / disabled label over a panel", b.id),
                got,
                want,
            );
            assert!(
                got < 4.5,
                "{}: disabled text is exempt, not readable: {got:.2}:1",
                b.id
            );
        }
        theme::set_active(theme::DARK, false);
    }

    /// Not a gate: prints every measured ratio so the audit tables and this
    /// file are filled from one run instead of by hand.
    /// `cargo test -p ebbtop-gui theme_contrast_report -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn theme_contrast_report() {
        for b in theme::BUILTIN {
            let p = b.palette;
            let v = styled(p, b.id == "light");
            println!("== {}", b.id);
            for (what, fg, bg, min) in text_pairs(&p, &v) {
                let got = contrast(fg, bg);
                println!("  {:<42} {got:6.2} (min {min})", what);
            }
            for (what, fg, bg, _) in gap_pairs(&p) {
                println!("  {:<42} {:.2} (gap candidate)", what, contrast(fg, bg));
            }
            println!(
                "  {:<42} {:.2} (min 3.0)",
                "selection fill against a panel",
                contrast(p.selection, p.box_fill)
            );
            let alpha = v.disabled_alpha;
            let fg = v.widgets.noninteractive.fg_stroke.color;
            println!(
                "  {:<42} {:.2}",
                "disabled label over a panel",
                contrast(over(fg, p.box_fill, alpha), p.box_fill)
            );
            for (frac, name) in [(0.0, "green"), (0.5, "amber"), (1.0, "red")] {
                println!(
                    "  heat {name:<10} page {:.2} panel {:.2}",
                    contrast(p.heat(frac), p.bg),
                    contrast(p.heat(frac), p.box_fill)
                );
            }
        }
        theme::set_active(theme::DARK, false);
    }
}
