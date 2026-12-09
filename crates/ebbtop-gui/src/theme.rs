//! Runtime colour themes: the palette, the built-in schemes, and the
//! user-editable theme files.
//!
//! The GUI used to hold its 17 palette colours as `const Color32` in
//! `widgets.rs`. They are now one [`Palette`] value, and every draw site reads
//! the *active* palette through `w::` accessors (`w::text()`, `w::dim()`, …).
//! That choice is deliberate: a `&Theme` threaded through every `draw`
//! signature would have touched the whole GUI for no behavioural gain, and the
//! accessor is a `Copy` read of a thread-local `Cell`, so a frame pays a few
//! nanoseconds per call rather than a lookup or a lock.
//!
//! Why a thread-local rather than a global: egui draws on one thread, so the
//! UI thread's `Cell` is the whole truth in the app, while each test thread
//! gets its own palette. A `RwLock<Palette>` would have made the pinned colour
//! tests order-dependent — one test setting the light theme would flip another
//! test's measurement — and an atomic `Cell` is also the cheapest read on the
//! frame path.
//!
//! Themes are data:
//!
//! - built in: `dark` (the default, byte-identical to the palette this shipped
//!   with), `light` and `contrast` (a high-contrast dark variant);
//! - user: one JSON file per theme in the `themes` folder beside `config.json`
//!   (`store::themes_dir()`), 17 `#rrggbb` keys, no paths and no host data. A
//!   file that fails to parse is reported by name and problem and the app
//!   stays on the default palette; it never applies a half-palette.
//!
//! `config.json` stores only the id string (`Config::theme`), exactly like
//! `language`: an unknown or missing id resolves to the default and is never
//! rewritten behind the user's back.

use std::cell::Cell;
use std::path::{Path, PathBuf};

use egui::Color32;

use crate::l10n::Key;

/// Blend `a` toward `b` by `t` in 0..=1, per channel. The one derivation the
/// bar surfaces and `heat()` are built from.
pub fn lerp(a: Color32, b: Color32, t: f32) -> Color32 {
    let t = t.clamp(0.0, 1.0);
    let m = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
    Color32::from_rgb(m(a.r(), b.r()), m(a.g(), b.g()), m(a.b(), b.b()))
}

/// WCAG 2.2 relative luminance (sRGB, per channel de-gamma). Used to measure
/// contrast and to decide which way a palette's graph lines must move.
pub fn luminance(c: Color32) -> f64 {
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

/// Which way a graph's value polyline moves off its series colour to read as
/// the bright top edge. A dark page wants the line lifted toward white; a light
/// page wants it pushed toward the text colour, because lightening a hue that
/// already reads on white washes it out (Light measured 2.38:1 before this).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GraphLine {
    /// Blend toward white. The shipped direction on every dark scheme.
    TowardWhite,
    /// Blend toward the palette's own `text`. The direction on a light page.
    TowardText,
}

/// The colours a theme owns. Every field is a colour the GUI paints; the
/// top bar and its rule are derived ([`Palette::bar`], [`Palette::bar_rule`])
/// so a light theme cannot inherit a dark bar.
///
/// `faint` is the striped-row / table-background shade (`Visuals::faint_bg_color`);
/// it is part of the palette because the row text sits on it and the contrast
/// gate measures that pair.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Palette {
    pub bg: Color32,
    pub box_fill: Color32,
    pub line: Color32,
    pub dim: Color32,
    pub text: Color32,
    pub accent: Color32,
    pub ok: Color32,
    pub warn: Color32,
    pub bad: Color32,
    pub rx: Color32,
    pub tx: Color32,
    pub cpu: Color32,
    pub mem: Color32,
    pub gpu: Color32,
    pub disk: Color32,
    pub selection: Color32,
    pub selection_text: Color32,
    pub faint: Color32,
    /// Which way the graph's value polyline moves off its series colour.
    /// Not a theme-file key: a file carries 17 colours and this is derived
    /// from them (`graph_dir_for`), so an old file still loads and a light
    /// page gets the light-page direction without a new key.
    pub graph_dir: GraphLine,
}

impl Palette {
    /// The graph's value polyline colour, from one of this palette's series
    /// hues. The direction is the palette's own: white on a dark page, `text`
    /// on a light one, where lightening an already-dark hue washes it out
    /// (Light measured 2.38:1 against the page before this, 10.43:1 after).
    pub fn graph_line(&self, series: Color32, t: f32) -> Color32 {
        match self.graph_dir {
            GraphLine::TowardWhite => lerp(series, Color32::WHITE, t),
            GraphLine::TowardText => lerp(series, self.text, t),
        }
    }
    /// Fill of the window's top bar: `box` lifted 35% toward `line`
    /// (`bar_colors_derive_from_the_palette` pins the derivation per theme).
    pub fn bar(&self) -> Color32 {
        lerp(self.box_fill, self.line, 0.35)
    }

    /// The bar's bottom edge: `line` pulled 30% toward `accent`.
    pub fn bar_rule(self) -> Color32 {
        lerp(self.line, self.accent, 0.30)
    }

    /// Green -> amber -> red as `frac` goes 0 -> 1 (btop's default gradient),
    /// from this palette's own `ok`/`warn`/`bad`.
    pub fn heat(&self, frac: f32) -> Color32 {
        if frac < 0.5 {
            lerp(self.ok, self.warn, frac * 2.0)
        } else {
            lerp(self.warn, self.bad, (frac - 0.5) * 2.0)
        }
    }

    /// The 17 free keys a theme file carries, in the documented order. The
    /// top bar and its rule are absent on purpose: they are derived.
    pub fn file_keys(&self) -> [(&'static str, Color32); 17] {
        [
            ("bg", self.bg),
            ("box", self.box_fill),
            ("line", self.line),
            ("dim", self.dim),
            ("text", self.text),
            ("accent", self.accent),
            ("ok", self.ok),
            ("warn", self.warn),
            ("bad", self.bad),
            ("rx", self.rx),
            ("tx", self.tx),
            ("cpu", self.cpu),
            ("mem", self.mem),
            ("gpu", self.gpu),
            ("disk", self.disk),
            ("selection", self.selection),
            ("selection_text", self.selection_text),
        ]
    }

    /// The palette as a theme file's JSON text, with a trailing newline. Used
    /// by "write the active theme as a file", which is also the documented
    /// worked example of the schema.
    pub fn to_json(self) -> String {
        let keys = self.file_keys();
        let body: Vec<String> = keys
            .iter()
            .map(|(k, c)| format!("  \"{k}\": \"#{:02x}{:02x}{:02x}\"", c.r(), c.g(), c.b()))
            .collect();
        format!("{{\n{}\n}}\n", body.join(",\n"))
    }
}

/// Minimum height for every pointer target (WCAG 2.2 AA 2.5.8, audit
/// A-12). Applied as the interact-size floor for controls and as the
/// floor for table row pitch, so the two heights the app is built from
/// cannot drift under the criterion.
pub const INTERACTIVE_MIN_H: f32 = 24.0;

/// The shipped dark scheme. Every value is the literal this app shipped as a
/// `const` before themes existed, with one deliberate exception: `dim` was
/// lightened for A-6 (see the audit) so secondary text clears AA on the
/// status bar and striped rows. `default_palette_is_the_shipped_dark_literals`
/// pins the set, and the pinned contrast table in `widgets.rs` records the
/// re-measured ratios.
pub const DARK: Palette = Palette {
    bg: Color32::from_rgb(0x10, 0x12, 0x16),
    box_fill: Color32::from_rgb(0x16, 0x19, 0x1f),
    line: Color32::from_rgb(0x2c, 0x31, 0x3a),
    dim: Color32::from_rgb(0x81, 0x89, 0x94),
    text: Color32::from_rgb(0xd8, 0xdc, 0xe2),
    accent: Color32::from_rgb(0x5f, 0xb3, 0xe6),
    ok: Color32::from_rgb(0x5c, 0xc8, 0x6e),
    warn: Color32::from_rgb(0xe6, 0xb4, 0x50),
    bad: Color32::from_rgb(0xe6, 0x5c, 0x5c),
    rx: Color32::from_rgb(0x5f, 0xb3, 0xe6),
    tx: Color32::from_rgb(0xc0, 0x7f, 0xe0),
    cpu: Color32::from_rgb(0x5f, 0xb3, 0xe6),
    mem: Color32::from_rgb(0x5c, 0xc8, 0x6e),
    gpu: Color32::from_rgb(0xc0, 0x7f, 0xe0),
    disk: Color32::from_rgb(0xe6, 0xb4, 0x50),
    selection: Color32::from_rgb(0x2a, 0x6d, 0x8f),
    selection_text: Color32::WHITE,
    faint: Color32::from_rgb(0x1b, 0x1f, 0x26),
    graph_dir: GraphLine::TowardWhite,
};

/// A light scheme. Not a hue swap: the semantic hues are darkened until each
/// one clears 3:1 against both `bg` and `box`, because a green that reads on
/// black is invisible on white.
pub const LIGHT: Palette = Palette {
    bg: Color32::from_rgb(0xf4, 0xf6, 0xf8),
    box_fill: Color32::from_rgb(0xff, 0xff, 0xff),
    line: Color32::from_rgb(0xc5, 0xcc, 0xd5),
    dim: Color32::from_rgb(0x4f, 0x5a, 0x66),
    text: Color32::from_rgb(0x12, 0x16, 0x1c),
    accent: Color32::from_rgb(0x0f, 0x5f, 0x8c),
    ok: Color32::from_rgb(0x12, 0x6b, 0x2b),
    warn: Color32::from_rgb(0x7a, 0x52, 0x00),
    bad: Color32::from_rgb(0xa5, 0x1b, 0x18),
    rx: Color32::from_rgb(0x0f, 0x5f, 0x8c),
    tx: Color32::from_rgb(0x5b, 0x2f, 0x8a),
    cpu: Color32::from_rgb(0x0f, 0x5f, 0x8c),
    mem: Color32::from_rgb(0x12, 0x6b, 0x2b),
    gpu: Color32::from_rgb(0x5b, 0x2f, 0x8a),
    disk: Color32::from_rgb(0x7a, 0x52, 0x00),
    selection: Color32::from_rgb(0x1d, 0x62, 0x85),
    selection_text: Color32::WHITE,
    faint: Color32::from_rgb(0xe9, 0xed, 0xf2),
    // A light page: the polyline darkens toward the text colour, the only
    // direction that clears 3:1 here (`widgets::tests::wcag_non_text_contrast_for_graph_lines`).
    graph_dir: GraphLine::TowardText,
};

/// A high-contrast dark scheme: pure black page, white text, brighter hues.
/// For low-vision use and for displays where the default greys wash out.
pub const CONTRAST: Palette = Palette {
    bg: Color32::from_rgb(0x00, 0x00, 0x00),
    box_fill: Color32::from_rgb(0x0b, 0x0e, 0x12),
    line: Color32::from_rgb(0x3d, 0x46, 0x53),
    dim: Color32::from_rgb(0xb3, 0xbc, 0xc7),
    text: Color32::from_rgb(0xff, 0xff, 0xff),
    accent: Color32::from_rgb(0x8c, 0xcd, 0xf5),
    ok: Color32::from_rgb(0x7e, 0xf2, 0x9a),
    warn: Color32::from_rgb(0xff, 0xcb, 0x52),
    bad: Color32::from_rgb(0xff, 0x8a, 0x80),
    rx: Color32::from_rgb(0x8c, 0xcd, 0xf5),
    tx: Color32::from_rgb(0xe0, 0xa8, 0xff),
    cpu: Color32::from_rgb(0x8c, 0xcd, 0xf5),
    mem: Color32::from_rgb(0x7e, 0xf2, 0x9a),
    gpu: Color32::from_rgb(0xe0, 0xa8, 0xff),
    disk: Color32::from_rgb(0xff, 0xcb, 0x52),
    selection: Color32::from_rgb(0x2b, 0x6f, 0x8f),
    selection_text: Color32::WHITE,
    faint: Color32::from_rgb(0x15, 0x1a, 0x21),
    graph_dir: GraphLine::TowardWhite,
};

/// A shipped scheme: stable id (what `config.json` stores), its localized
/// name key, and the palette.
#[derive(Clone, Copy, Debug)]
pub struct Builtin {
    pub id: &'static str,
    pub name: Key,
    pub palette: Palette,
}

/// The default theme's id: what a missing or unknown `config.json` value
/// resolves to, and what an unreadable user theme falls back to.
pub const DEFAULT_ID: &str = "dark";

/// Every shipped scheme, default first. The contrast gate iterates this list,
/// so a theme added here without a pinned table fails the gate.
pub const BUILTIN: [Builtin; 3] = [
    Builtin {
        id: "dark",
        name: Key::ThemeDark,
        palette: DARK,
    },
    Builtin {
        id: "light",
        name: Key::ThemeLight,
        palette: LIGHT,
    },
    Builtin {
        id: "contrast",
        name: Key::ThemeContrast,
        palette: CONTRAST,
    },
];

/// Whether a theme is a light one. Only used to pick the egui `Visuals` base
/// (`Visuals::light()` vs `Visuals::dark()`); the palette itself is explicit.
fn is_light(id: &str) -> bool {
    id == "light"
}

/// The egui `Visuals` a palette paints with. `light_base` picks whether egui's
/// light or dark widget defaults (button fills, strokes, text cursor) are the
/// starting point; the palette then owns every surface this app paints.
pub fn visuals(p: &Palette, light_base: bool) -> egui::Visuals {
    let mut v = if light_base {
        egui::Visuals::light()
    } else {
        egui::Visuals::dark()
    };
    v.panel_fill = p.bg;
    v.window_fill = p.box_fill;
    v.extreme_bg_color = p.bg;
    v.faint_bg_color = p.faint;
    v.selection.bg_fill = p.selection;
    v
}

/// How a theme's name renders. Built-ins are localized; a user theme's name is
/// user data, so it renders verbatim (file stem) and is never translated.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ThemeName {
    Builtin(Key),
    Literal(String),
}

/// One theme in the picker: built-in or read from a file.
#[derive(Clone, Debug)]
pub struct Theme {
    /// Stable id: the built-in id, or a user file's stem.
    pub id: String,
    pub name: ThemeName,
    pub palette: Palette,
    /// True when this palette came from a file in the themes folder.
    pub user_file: Option<PathBuf>,
    /// True when a user file replaced a built-in of the same id.
    pub shadows_builtin: bool,
    /// Which egui `Visuals` to start from. Kept as a field so a user theme
    /// cannot ask for a light base it has no file key for.
    pub light_base: bool,
}

impl Theme {
    /// The name to draw. `None` means "a localized key exists" — the caller
    /// resolves it with the active locale.
    pub fn literal_name(&self) -> Option<&str> {
        match &self.name {
            ThemeName::Builtin(_) => None,
            ThemeName::Literal(s) => Some(s),
        }
    }

    pub fn key_name(&self) -> Option<Key> {
        match self.name {
            ThemeName::Builtin(k) => Some(k),
            ThemeName::Literal(_) => None,
        }
    }
}

/// The built-in themes as `Theme` values, default first.
pub fn builtin_themes() -> Vec<Theme> {
    BUILTIN
        .iter()
        .map(|b| Theme {
            id: b.id.to_string(),
            name: ThemeName::Builtin(b.name),
            palette: b.palette,
            user_file: None,
            shadows_builtin: false,
            light_base: is_light(b.id),
        })
        .collect()
}

/// A user theme file that could not be used. The draw layer renders it as one
/// line naming the file and the problem; the app stays on the default palette.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ThemeFileError {
    /// File name only (no directory), so a note never prints a home path.
    pub file: String,
    /// What was wrong, in English (a diagnostic, like a log line).
    pub problem: String,
}

/// Parse one theme file. `Ok` only when all 17 keys are present, each a
/// `#rrggbb` string: a file missing a key or carrying a bad value is rejected
/// whole rather than defaulting that one colour silently.
pub fn parse_theme(text: &str) -> Result<Palette, String> {
    fn hex(s: &str) -> Option<Color32> {
        let h = s.strip_prefix('#')?;
        if h.len() != 6 || !h.chars().all(|c| c.is_ascii_hexdigit()) {
            return None;
        }
        let v = u32::from_str_radix(h, 16).ok()?;
        Some(Color32::from_rgb((v >> 16) as u8, (v >> 8) as u8, v as u8))
    }
    let v: serde_json::Value =
        serde_json::from_str(text).map_err(|e| format!("invalid JSON: {e}"))?;
    let obj = v
        .as_object()
        .ok_or_else(|| "the file must be a JSON object of colour keys".to_string())?;
    let get = |k: &str| -> Result<Color32, String> {
        let raw = obj
            .get(k)
            .ok_or_else(|| format!("missing colour \"{k}\""))?;
        let s = raw
            .as_str()
            .ok_or_else(|| format!("\"{k}\" is not a string, expected #rrggbb"))?;
        hex(s).ok_or_else(|| format!("\"{k}\" is \"{s}\", expected #rrggbb"))
    };
    let bg = get("bg")?;
    let box_fill = get("box")?;
    let line = get("line")?;
    let dim = get("dim")?;
    let text = get("text")?;
    let accent = get("accent")?;
    let ok = get("ok")?;
    let warn = get("warn")?;
    let bad = get("bad")?;
    let rx = get("rx")?;
    let tx = get("tx")?;
    let cpu = get("cpu")?;
    let mem = get("mem")?;
    let gpu = get("gpu")?;
    let disk = get("disk")?;
    let selection = get("selection")?;
    let selection_text = get("selection_text")?;
    Ok(Palette {
        bg,
        box_fill,
        line,
        dim,
        text,
        accent,
        ok,
        warn,
        bad,
        rx,
        tx,
        cpu,
        mem,
        gpu,
        disk,
        selection,
        selection_text,
        // A file carries 17 keys; the striped-row shade follows from the
        // panel and its border, the same way the top bar does.
        faint: lerp(box_fill, line, 0.20),
        // The graph-line direction is derived from the page and its text, not
        // read from the file: a light page darkens its polylines toward `text`,
        // a dark one lifts them toward white. That keeps the documented 17-key
        // schema and every theme file written before this existed loadable
        // (`an_old_seventeen_key_file_still_parses`).
        graph_dir: graph_dir_for(bg, text),
    })
}

/// The graph-line direction a page implies: toward `text` when the page is
/// lighter than its text (a light scheme), toward white otherwise.
fn graph_dir_for(bg: Color32, text: Color32) -> GraphLine {
    if luminance(bg) > luminance(text) {
        GraphLine::TowardText
    } else {
        GraphLine::TowardWhite
    }
}

/// Load every `*.json` theme in `dir`. Missing directory is not an error (a
/// fresh install has no themes folder). Returned in file-name order after the
/// built-ins; a user file whose id equals a built-in's replaces it and is
/// marked so the pane can say whose palette is in use.
pub fn load_dir(dir: Option<&Path>) -> (Vec<Theme>, Vec<ThemeFileError>) {
    let mut themes = builtin_themes();
    let mut errors = Vec::new();
    let Some(dir) = dir else {
        return (themes, errors);
    };
    let Ok(rd) = std::fs::read_dir(dir) else {
        return (themes, errors);
    };
    let mut files: Vec<PathBuf> = rd
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| {
            p.is_file()
                && p.extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|e| e.eq_ignore_ascii_case("json"))
        })
        .collect();
    files.sort();
    for path in files {
        let file = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("(unnamed)")
            .to_string();
        let id = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_string();
        if id.is_empty() {
            errors.push(ThemeFileError {
                file,
                problem: "the file name gives the theme no id".into(),
            });
            continue;
        }
        let text = match std::fs::read_to_string(&path) {
            Ok(t) => t,
            Err(e) => {
                errors.push(ThemeFileError {
                    file,
                    problem: format!("cannot be read: {e}"),
                });
                continue;
            }
        };
        match parse_theme(&text) {
            Ok(palette) => {
                let shadows_builtin = BUILTIN.iter().any(|b| b.id == id);
                let light_base = is_light(&id);
                let theme = Theme {
                    id: id.clone(),
                    name: ThemeName::Literal(id),
                    palette,
                    user_file: Some(path),
                    shadows_builtin,
                    light_base,
                };
                if let Some(slot) = themes.iter_mut().find(|t| t.id == theme.id) {
                    *slot = theme;
                } else {
                    themes.push(theme);
                }
            }
            Err(problem) => errors.push(ThemeFileError { file, problem }),
        }
    }
    (themes, errors)
}

/// Write `p` as `<dir>/<id>.json`, creating the folder. This is the worked
/// example the pane offers: the user gets a file with all 17 keys to edit.
pub fn write_file(dir: &Path, id: &str, p: &Palette) -> std::io::Result<PathBuf> {
    std::fs::create_dir_all(dir)?;
    let path = dir.join(format!("{id}.json"));
    std::fs::write(&path, p.to_json())?;
    Ok(path)
}

/// Resolve a stored id against the loaded themes. Unknown, blank or missing
/// ids resolve to the default theme (index 0), never to a guess.
pub fn resolve(themes: &[Theme], id: &str) -> usize {
    themes.iter().position(|t| t.id == id).unwrap_or(0)
}

thread_local! {
    /// The palette the `w::` accessors read on this thread.
    static ACTIVE: Cell<Palette> = const { Cell::new(DARK) };
    /// Whether that palette wants egui's light widget defaults.
    static LIGHT_BASE: Cell<bool> = const { Cell::new(false) };
}

/// The palette currently being drawn with.
pub fn active() -> Palette {
    ACTIVE.with(|c| c.get())
}

/// Whether the active theme draws on egui's light widget base.
pub fn active_is_light() -> bool {
    LIGHT_BASE.with(|c| c.get())
}

/// Make `p` the palette this thread draws with. Called once per theme change,
/// not per frame; the app also re-applies the egui `Visuals` from it.
pub fn set_active(p: Palette, light_base: bool) {
    ACTIVE.with(|c| c.set(p));
    LIGHT_BASE.with(|c| c.set(light_base));
}

/// Make `theme` active: its palette and its `Visuals` base.
pub fn set_active_theme(theme: &Theme) {
    set_active(theme.palette, theme.light_base);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(s: &str) -> Color32 {
        let h = s.strip_prefix('#').unwrap();
        let v = u32::from_str_radix(h, 16).unwrap();
        Color32::from_rgb((v >> 16) as u8, (v >> 8) as u8, v as u8)
    }

    /// The default theme is the palette this app shipped as `const`s: every
    /// value is compared to the literal that used to stand in `widgets.rs`, so
    /// existing installs cannot change colour on upgrade. `dim` is the one
    /// deliberate exception (lightened for A-6; see the audit).
    #[test]
    fn default_palette_is_the_shipped_dark_literals() {
        let p = DARK;
        for (got, want) in [
            (p.bg, hex("#101216")),
            (p.box_fill, hex("#16191f")),
            (p.line, hex("#2c313a")),
            (p.dim, hex("#818994")),
            (p.text, hex("#d8dce2")),
            (p.accent, hex("#5fb3e6")),
            (p.ok, hex("#5cc86e")),
            (p.warn, hex("#e6b450")),
            (p.bad, hex("#e65c5c")),
            (p.rx, hex("#5fb3e6")),
            (p.tx, hex("#c07fe0")),
            (p.cpu, hex("#5fb3e6")),
            (p.mem, hex("#5cc86e")),
            (p.gpu, hex("#c07fe0")),
            (p.disk, hex("#e6b450")),
            (p.selection, hex("#2a6d8f")),
            (p.selection_text, hex("#ffffff")),
            (p.faint, hex("#1b1f26")),
        ] {
            assert_eq!(got, want, "default theme drifted from the shipped literal");
        }
        assert_eq!(p.bar(), hex("#1e2128"), "top bar fill must not move");
        assert_eq!(p.bar_rule(), hex("#3b586e"), "bar rule must not move");
        assert_eq!(DEFAULT_ID, "dark");
        assert_eq!(
            BUILTIN[0].palette, DARK,
            "the default must be shipped first"
        );
    }

    /// Every shipped theme derives its own bar from its own box/line, so no
    /// theme inherits a bar that belongs to another scheme.
    #[test]
    fn every_theme_derives_its_own_bar() {
        for b in BUILTIN {
            let p = b.palette;
            assert_eq!(p.bar(), lerp(p.box_fill, p.line, 0.35), "{}", b.id);
            assert_eq!(p.bar_rule(), lerp(p.line, p.accent, 0.30), "{}", b.id);
            assert_ne!(p.bar(), p.bg, "{}: the bar must not be the page fill", b.id);
        }
        // The light theme must not carry the dark bar: this is the regression
        // the derivation exists to prevent.
        assert_ne!(LIGHT.bar(), DARK.bar());
    }

    /// A theme file round-trips through the documented schema: export, parse,
    /// same palette.
    #[test]
    fn theme_file_round_trips() {
        for b in BUILTIN {
            let text = b.palette.to_json();
            let back = parse_theme(&text).expect("shipped theme must round-trip");
            // `faint` is not a file key, so compare the 17 that are.
            assert_eq!(back.file_keys(), b.palette.file_keys(), "{}", b.id);
        }
    }

    /// A missing key and a bad hex value are both rejected whole, naming the
    /// key — never silently defaulted.
    #[test]
    fn bad_theme_files_are_rejected_whole() {
        let full = DARK.to_json();
        let missing = full.replace("  \"bg\": \"#101216\",\n", "");
        let err = parse_theme(&missing).expect_err("a missing key must be rejected");
        assert!(err.contains("\"bg\""), "{err}");

        let bad = full.replace("\"#101216\"", "\"#12zz16\"");
        let err = parse_theme(&bad).expect_err("a bad hex value must be rejected");
        assert!(err.contains("\"bg\"") && err.contains("12zz16"), "{err}");

        let short = full.replace("\"#101216\"", "\"#1012167\"");
        assert!(parse_theme(&short).is_err(), "seven digits is not #rrggbb");

        assert!(parse_theme("[]").is_err(), "an array is not a theme");
        assert!(parse_theme("{").is_err(), "truncated JSON must not parse");
    }

    /// A theme file written before the graph-line direction existed carries the
    /// same 17 keys and must still load: the direction is derived from the file's
    /// own `bg`/`text`, not read as a key, so no existing file becomes invalid
    /// and none needs editing.
    #[test]
    fn an_old_seventeen_key_file_still_parses() {
        let text = DARK.to_json();
        assert_eq!(text.matches(": \"#").count(), 17, "the schema is 17 keys");
        let dark = parse_theme(&text).expect("the shipped dark keys must load");
        assert_eq!(dark.graph_dir, GraphLine::TowardWhite, "dark page");

        let light = parse_theme(&LIGHT.to_json()).expect("the light keys must load");
        assert_eq!(
            light.graph_dir,
            GraphLine::TowardText,
            "a light page derived from its own bg/text"
        );
        // A hand-written file with a light page and no new key: same derivation.
        let mut pale = LIGHT;
        pale.bg = Color32::from_rgb(0xfa, 0xfa, 0xfa);
        assert_eq!(
            parse_theme(&pale.to_json()).unwrap().graph_dir,
            GraphLine::TowardText
        );
    }

    /// Loading a folder: a good file is listed, a broken one is reported by
    /// name and leaves the built-ins untouched.
    #[test]
    fn load_dir_lists_good_files_and_reports_broken_ones() {
        let dir = std::env::temp_dir().join(format!(
            "ebbtop-theme-test-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("solar.json"), LIGHT.to_json()).unwrap();
        std::fs::write(dir.join("broken.json"), "{\"bg\": \"#123456\"}").unwrap();
        std::fs::write(dir.join("notes.txt"), "not a theme").unwrap();

        let (themes, errors) = load_dir(Some(&dir));
        assert_eq!(themes.len(), BUILTIN.len() + 1, "one user theme added");
        let solar = themes.iter().find(|t| t.id == "solar").expect("solar");
        assert_eq!(solar.literal_name(), Some("solar"));
        assert!(!solar.shadows_builtin);
        assert_eq!(errors.len(), 1, "one broken file: {errors:?}");
        assert_eq!(errors[0].file, "broken.json");
        assert!(
            errors[0].problem.contains("missing colour"),
            "{}",
            errors[0].problem
        );
        // The built-ins survive a broken file: no half-applied palette.
        assert_eq!(themes[0].palette, DARK);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A user file named like a built-in replaces it and says so.
    #[test]
    fn a_user_file_shadows_the_builtin_of_the_same_id() {
        let dir = std::env::temp_dir().join(format!(
            "ebbtop-theme-shadow-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("light.json"), LIGHT.to_json()).unwrap();
        let (themes, errors) = load_dir(Some(&dir));
        assert!(errors.is_empty(), "{errors:?}");
        assert_eq!(themes.len(), BUILTIN.len(), "no duplicate entry");
        let light = themes.iter().find(|t| t.id == "light").unwrap();
        assert!(light.shadows_builtin);
        assert!(light.user_file.is_some());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Resolution: known id wins, everything else is the default.
    #[test]
    fn unknown_ids_resolve_to_the_default() {
        let themes = builtin_themes();
        assert_eq!(themes[resolve(&themes, "light")].id, "light");
        assert_eq!(resolve(&themes, "nope"), 0);
        assert_eq!(resolve(&themes, ""), 0);
        assert_eq!(themes[resolve(&themes, "DARK")].id, "dark", "ids are exact");
    }

    /// The accessor reads what was set, and defaults to the shipped dark
    /// palette before any theme is chosen.
    #[test]
    fn accessors_read_the_active_palette() {
        // Not every test thread starts on dark (a sibling test may set a
        // palette), so pin both ends explicitly.
        set_active(DARK, false);
        assert_eq!(active(), DARK);
        assert!(!active_is_light());
        set_active(LIGHT, true);
        assert_eq!(crate::widgets::text(), LIGHT.text);
        assert_eq!(crate::widgets::bar(), LIGHT.bar());
        assert!(active_is_light());
        set_active(DARK, false);
        assert_eq!(crate::widgets::text(), DARK.text);
    }
}
