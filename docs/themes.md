# Themes

EbbTop draws from a runtime palette. Three schemes ship, and a user can add
their own without touching source or rebuilding. Settings → **Theme** lists
what is available, applies a pick immediately, and stores only the theme's id in
`config.json`.

## Shipped themes

| id | name in the pane | scheme |
|---|---|---|
| `dark` | Dark | the default; the scheme every release before themes shipped, unchanged |
| `light` | Light | a light page with darkened semantic hues |
| `contrast` | High contrast | a high-contrast dark scheme: black page, white text, brighter hues |

An existing install upgrades to `dark` (a missing `theme` key in `config.json`
resolves to it, exactly like a missing `language` resolves to English). An id
this build does not know resolves to `dark` too, and the raw value is kept as
written rather than rewritten behind the user's back.

The Theme setting is the **only** source of truth for the palette: the app does
not follow the desktop's dark/light preference. egui keeps a style per mode and
only the active one is written, so following the OS would have meant a mode
switch mid-session painting egui's default colours; `apply_style` pins egui to
the palette's own mode before writing the visuals
(`app::tests::an_os_theme_switch_at_runtime_keeps_the_palette`).

The three shipped schemes are contrast-gated per theme: `cargo test -p
ebbtop-gui --locked wcag_` measures every foreground/background pair the app
paints against that theme and requires AA (4.5:1 for text, 3:1 for the load
bars and the selection fill). The recorded numbers per theme are in
[accessibility-audit.md](accessibility-audit.md).

## User themes

A user theme is **one JSON file per theme**, in a `themes` folder beside
`config.json`:

| platform | folder |
|---|---|
| Windows | `%APPDATA%\ebbtop\themes\` |
| Linux | `$XDG_CONFIG_HOME/ebbtop/themes/` (usually `~/.config/ebbtop/themes/`) |
| macOS | `~/Library/Application Support/ebbtop/themes/` |

The Theme pane's **Open theme folder** button opens it (creating it if it does
not exist), shows the path, and **Reload** re-reads the folder without a
restart. **Save as file** writes the active theme into that folder as a complete,
editable example.

The file name (without `.json`) is the theme's id, and that id is what
`config.json` stores. A file named like a built-in (`dark.json`, `light.json`,
`contrast.json`) **replaces** that built-in; the row in the pane says so on
hover.

### Schema

A flat JSON object with exactly these 17 keys, each a `#rrggbb` string. All 17
are required.

| key | what it paints |
|---|---|
| `bg` | page background, graph backgrounds, text-field background |
| `box` | panel and window fill |
| `line` | panel borders and graph gridlines (decorative) |
| `dim` | secondary text: PID, state, MEM, workload cells, the age readout |
| `text` | body text and table cells |
| `accent` | pane titles, the wordmark, the selection ring |
| `ok` | LIVE badge, the green end of the load gradient |
| `warn` | STALE / CONNECTING badge, warnings, the amber stop |
| `bad` | DOWN badge, errors, the red end of the load gradient |
| `rx` | network receive |
| `tx` | network transmit |
| `cpu` | CPU graph and per-core metres |
| `mem` | memory and swap metres |
| `gpu` | GPU graph and VRAM metre |
| `disk` | disk usage and I/O |
| `selection` | selected-row fill |
| `selection_text` | text on a selected row |

Two surfaces are **derived**, not listed, so a light theme cannot inherit a dark
bar: the top bar is `box` lifted 35% toward `line`, and its one-pixel rule is
`line` pulled 30% toward `accent`. The striped-row shade is derived the same way,
`box` lifted 20% toward `line`, so it follows the panel it sits on.

The graph **value polyline** is derived too: each graph's series colour (`cpu`,
`mem`, `gpu`, `disk`, `rx`, `tx` or a `heat()` stop) is blended toward `text`
when the page is lighter than its text and toward white otherwise. That is what
keeps the line readable — 10.19:1 against the `light` page where the
always-toward-white blend measured 2.38:1, while `dark` and `contrast` keep
their exact previous bytes. The direction is not a file key, so a theme file is
still the 17 colours below and a file written before this existed loads
unchanged; the blend follows the file's own `bg` and `text`.

The default `dark` theme keeps the exact 19 values it shipped with before
themes existed (including a striped-row shade of `#1b1f26`, pinned by
`theme::tests::default_palette_is_the_shipped_dark_literals`), which is why an
upgrade cannot shift a shade. A user file gets the derivation above, so a file
that copies the `dark` values can differ from the built-in by one step on that
one row shade — invisible, and not a gate concern because user themes are not
gated.

```json
{
  "bg": "#101216",
  "box": "#16191f",
  "line": "#2c313a",
  "dim": "#7d8590",
  "text": "#d8dce2",
  "accent": "#5fb3e6",
  "ok": "#5cc86e",
  "warn": "#e6b450",
  "bad": "#e65c5c",
  "rx": "#5fb3e6",
  "tx": "#c07fe0",
  "cpu": "#5fb3e6",
  "mem": "#5cc86e",
  "gpu": "#c07fe0",
  "disk": "#e6b450",
  "selection": "#2a6d8f",
  "selection_text": "#ffffff"
}
```

That object is the `dark` theme's 17 keys. Saved as `mine.json` it is a second
dark theme under its own id; saved as `dark.json` it replaces the built-in (see
above).

### What is refused, and how

A file is accepted whole or not at all:

- invalid JSON,
- a missing key (the note names it, e.g. `accent`),
- a value that is not a `#rrggbb` string (the note quotes it),
- a file with no usable name.

A refused file is **not** loaded and does not reach the palette: the app stays
on the theme it had (when the theme in use is the file that broke, Reload keeps
its last good colours; at launch, with no earlier copy, a broken file falls
back to the default `dark`), and the Theme pane shows one line naming the file and the
problem (`mytheme.json: missing colour "accent"`). Fix the file and press
**Reload**; no restart is needed.

### User themes are not contrast-checked

The three shipped schemes pass the WCAG gate. A hand-written file cannot be
policed — a file with `text` the same colour as `bg` renders an unreadable
window — so the pane states that in one line, and this doc says it again. Use
`Save as file` as the starting point: it writes a complete file that already
passes.

### What a theme file may not contain

Only the 17 colours. No paths, host names, addresses or tokens: the file is read
verbatim into the palette and nothing in it is executed, printed to a log, or
sent anywhere. Theme names are user data and render verbatim in the picker in
every interface language.
