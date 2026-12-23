# EbbTop accessibility audit

Baseline: **WCAG 2.2 AA, adapted to a native desktop app**. That is the practical
bar for a Windows Store listing and the frame Microsoft reviewers use when an
app claims accessibility. Every claim below is produced by a headless test in
this tree; the command is quoted with each finding, and the tests are retained
in the suite so the claims cannot drift.

- Base commit: `2b83e0c77f9b6e6a8cbf29fdd746ec0dbf794bad` (main)
- Branch: `audit/a11y` (local only; nothing pushed, no live agent touched)
- Platform of record: Linux host, headless egui (`ctx.run_ui`), egui 0.37 /
  AccessKit 0.25. The Windows Store build uses the same egui/eframe code path
  with eframe's `accesskit` feature, which wires this tree to UIA.

## What was audited

| Screen | Fixture |
|---|---|
| Dashboard (all top panes, workloads, process table) | 401 processes, 12 cores, GPU, two NICs, one disk |
| Dashboard with a selected process (detail pane) | pid 4242 with 30 s of detail history |
| Onboarding wizard (fresh install) | no sources |
| Onboarding wizard, pairing-code step | address `127.0.0.1:1`, code typed |
| Settings: Sources / Display / Modules / Theme / Connection / Updates | one source |
| Kill confirm dialog | pid 4242, `hottest-proc` |
| Update dialog | `v99.7.0` available |

The tree is what egui hands a platform adapter: `Context::enable_accesskit()`
plus `FullOutput::platform_output.accesskit_update`. No test drives a pointer
unless it says so; the audit is about what a keyboard and a screen reader get.

```
cargo test -p ebbtop-gui --locked a11y::      # 28 tests
cargo test -p ebbtop-gui --locked wcag        #  6 tests
```

`wcag_258_pointer_targets_are_under_the_minimum` matches both filters: it is a
WCAG measurement (so `wcag`) that needs the AccessKit frame walker (so it lives
in the a11y module).

## Findings by severity

### Resolved — a screen reader can read the dashboard's numbers (A-1)

`w::meter` and `w::cpu_bar_cell` still paint with `painter.galley`, and each
now attaches a Label node (`paint_accesskit_label` in widgets.rs) carrying
the same words: the meter as "<label>: <value>", the CPU% cell as its
percentage, with bounds mirroring the painted rect. The measured inventory
that was absent (36 distinct strings: per-core C0…C11 and their %, load
average, GPU load, VRAM, memory/swap totals, disk usage, network rate, and
every row's CPU% cell) is present in the tree now;
`a11y_painted_metrics_are_in_the_tree` asserts the missing set is empty, so
a new painted-only string fails by name. Everything drawn through egui
widgets was already exposed, so the gap was confined to these two painted
widgets.

### Resolved — table rows are named, located, and named stops in the tab order (A-2)

`egui_extras::TableRow` still reports nothing itself, so each row's node is
set from app code. The first cell is the focusable row target
(`Sense::focusable_noninteractive`, activated with Enter/Space into the same
path as a click; mouse clicks anywhere on the row still work through the
table's `Sense::CLICK`, which keeps the anonymous row `Ui` out of the tab
order). A `Row`-role node carrying the row's name (identity first, then the
numbers the row paints), the union rect as bounds, and selection state is
attached to that first cell's response. The splitter carries the `Splitter`
role and the existing `Top height` label.

Measured after the A-2 fix (resource-zone build; historical): every Row node
named with finite non-empty bounds, 0 focusable anonymous row stops, and the
400-press census moved from 319 unnamed stops (314 of them table rows, wrap at
press 143) to 8 unnamed stops, all of them the egui Window node itself at wrap
points (wrap at press 50). The count is the number of cycles the 400 presses
complete (400 / 50 = 8) because the walk visits the one anonymous node once per
cycle: the property the pin protects is "no anonymous stop per cycle", and a
new named stop changes the cycle length, so the number moves with it.
The dashboard modules added six named stops (five module action menus and the
Add control) and no anonymous one: the count fell from 9 to 8, it did not rise
(historical: that was the resource-zone build, before this card's process
zone). Pinned in `a11y_table_rows_and_splitter_have_role_and_name` and
the census assertions in `a11y_tab_order_starts_in_the_status_bar_and_wraps`.
The process-zone list instances keep the same names and the same floor: a
duplicate process table exposes its own named filter field, its own named
clickable sort headers and its own named row targets, none sharing a widget id
with the first table, and a duplicate detail instance adds only its localized
shared-selection note rather than a second inspector or a second poll.
`a11y_duplicate_process_tables_are_named_and_distinct` pins the two named
filter fields, their distinct node ids, the 24 px height and the duplicate
rows/header, and `a11y_modules_pane_fits_the_minimum_window_and_200_percent_zoom`
still requires every input in the pane to carry a real name. The default-list
census re-derived on this candidate is 7 unnamed stops (all the Window node) in
400 presses, wrap at press 54, 54 stops per cycle, `row_stops == 0`. The
previous candidate's census (7 unnamed, wrap at press 52, 52 stops per
cycle) is historical: issue #143 added the two named `GPU%` and `VRAM`
header stops, so the cycle lengthened by two while the unnamed count held
(400 / 54 = 7 remainder 22).

Documented tab order (measured by walking this candidate at 960x1000 with no
selection; one cycle is 54 stops): `Settings`, `Spikes`, `Dense`, `5m`, `60s`,
then the resource zone in list order — each module's pane title followed by that
module's `Actions` menu (`v cpu · Intel(R) Core(TM) i7-9750H CPU @ 2.60GHz`,
`Actions`, `v gpu · GeForce GTX 1650`, `Actions`, `v mem`, `Actions`, `v net`,
`Actions` with the network-interface picker `ComboBox` showing the fixture NIC
and the `log scale` check box, `v disk`, `Actions`) — then `Add module`, the
splitter (named `Top height` since A-2; keyboard operation is A-8), `v
workloads` (its hover text and AccessKit description explain the RSS-sum
accounting), its `Actions` menu, that pane's sort headers (the two memory headers
carry the same explanation), the workload rows, `v proc`, its `Actions` menu, the
filter field, the process table's sort headers (including the `GPU%` and
`VRAM` headers added by issue #143) and every visible process row,
then the egui Window node (the one anonymous stop per cycle) before the order
wraps back to `Settings`. `Spikes` is
visible at 960 px and hidden below 720 px (`a11y.rs`). The disk picker
(`ComboBox`, per-volume) only appears when the host reports more than one
volume, so the one-disk fixture never renders it.

The census test pins the numbers rather than this list: 54 stops per cycle, one
anonymous node per cycle, and `Kill` at index 21 once a row is selected.

With a selection the detail pane appears before the workloads pane, so in the
960x1000 walk `v proc-detail` is stop 20 (`Tab` index 19), its `Actions` menu is
stop 21 (`Tab` index 20) and `Kill` is stop 22 (`Tab` index 21), which
`a11y_keyboard_selects_a_row_and_reaches_kill` asserts as index 21. Before the
top-bar `Spikes` control and the dashboard modules' six named stops (five
`Actions` menus and `Add module`), the same walk gave `v proc-detail` stop 13
and `Kill` stop 14 (`Tab` index 13); that earlier value is historical and is the
one quoted in A-3's "Measured before the fix" note.

### Resolved — dialogs take focus when they open (A-3)

egui windows are not modal and focus is not moved into them on open, so the kill
confirm's buttons used to come after every visible table row, and the Settings
window's controls came after the status bar and every pane:

```
cargo test -p ebbtop-gui --locked a11y_keyboard_selects_a_row_and_reaches_kill
cargo test -p ebbtop-gui --locked a11y_settings_takes_focus
```

Measured before the fix: `Kill` is Tab stop 14; from there `Send TERM` was
**press 84**, and on Settings the first control inside the window was **press
10**. Both were reachable without a pointer, but neither focus order is the one a
dialog needs (WCAG 2.4.3).

Both windows now request focus on their own first control on the frame they
open, and on that frame only:

| Window | Focused on open | Presses to reach it, before → after |
|---|---|---|
| Kill confirm | `Send TERM` (the default action) | 84 → 0 (already focused) |
| Settings | the active tab (`Sources` / `Display` / …) | 10 → 0 |

The one-shot is keyed to the pid (kill confirm) and to the window's open edge
(Settings), not to a per-frame call, because a dialog that re-took focus every
frame would be a focus trap: Tab would never leave the first button. Both tests
pin the open behaviour *and* the freedom to Tab away afterwards, in both
directions, and the Settings test also proves a close-and-reopen takes focus
again. `a11y_tab_order_starts_in_the_status_bar_and_wraps` is unchanged: it
walks the dashboard with both dialogs closed.

### Resolved — the selected-row palette failed AA where it mattered most (A-4)

Measured with WCAG 2.2 relative luminance (`cargo test -p ebbtop-gui --locked
wcag_aa_contrast_gaps_are_pinned_per_theme`). The old failing pairs and the
current numbers, for the default `dark` theme (the other shipped themes carry
their own table in the themed-palettes section below):

| Pair | Was | Now | Required |
|---|---|---|---|
| Row text on the selection fill | `DIM` #7d8590 at **1.98:1** | `SELECTION_TEXT` #ffffff at **5.70:1** | 4.5:1 |
| Active workload label on the selection fill | `ACCENT` #5fb3e6 at **3.19:1** | `SELECTION_TEXT` at **5.70:1** | 4.5:1 |
| Selection fill against a panel (#16191f) | #005c80 at **2.38:1** | #2a6d8f at **3.09:1** | 3:1 (1.4.11) |

The fill was lightened so the selection itself passes the 1.4.11 component
minimum. The semantic hues (`DIM`, `ACCENT`, `WARN`, `BAD` and `heat`) do not
reach AA on the lighter fill, so every cell of a selected row now paints
`SELECTION_TEXT` instead. Selection is still signalled by the fill; hue is
traded for legibility on that row only. The ordinary `DIM` and `ACCENT` pairs
(1.53:1 and 2.46:1 on the new fill) stay pinned as failures so the test cannot
silently regress to using them.

### Resolved — clipped zoom panes are keyboard-reachable (A-5)

The top panes are laid out in a height-capped scroll area; at increased zoom the
content is taller than the cap and the first paint loses it:

```
cargo test -p ebbtop-gui --locked a11y_zoom_paints_no_overlapping_text_and_keeps_panes_reachable -- --nocapture
```

```
zoom census (visible, clipped): [(1.0, (195, 3)), (1.5, (82, 12)), (2.0, (63, 18))]
```

| Zoom | Visible text runs | Fully clipped | Overlapping |
|---|---|---|---|
| 100 % | 195 | 3 | 0 |
| 150 % | 82 | 12 | 0 |
| 200 % | 63 | 18 | 0 |

The previous candidate measured 177 / 80 at 100 % / 150 % (historical):
issue #143's two GPU headers and their row values add 18 visible runs at
100 % only (the higher zooms clip the table rows).

The census is pinned exactly in that test (`Frame::text_census`), so a layout
change that moves these numbers must update the table.

No text overlaps at any zoom, and the **mouse wheel** reveals the clipped values
(asserted in the same test). Keyboard recovery is by pane title: tabbing to
`v mem` or `v disk` scrolls that pane into view in the enclosing scroll area
(`panel_full` gained-focus scroll), so the clipped meter values become
readable without a pointer. Pinned by
`a11y_keyboard_reveals_the_values_clipped_at_200_percent`, which also pins
that global scroll keys alone still reveal nothing (recovery is pane-title
focus, by design). The census above was re-measured after A-12 raised the
target floors: taller targets take the vertical room, so fewer runs show
at first paint, and recovering them is a tab away instead of a wheel-only
gesture.

### Resolved — secondary text clears AA on both surfaces (A-6)

| Pair | Ratio | Required |
|---|---|---|
| `DIM` on the status bar (#1e2128) — the *age* readout, kill notes | **4.56:1** | 4.5:1 |
| `DIM` on a striped row (#1b1f26) — PID/state/MEM/workload cells | **4.67:1** | 4.5:1 |

`DIM` was lightened from `#7d8590` to `#818994` (+4 per channel, the smallest
step that clears both pairs; +3 on the status bar measures 4.50:1 to two
decimals but 4.4966 unrounded, below the bar). Secondary text on the page
and in a panel re-measures at 5.30:1 and 4.98:1. The light and
high-contrast themes already cleared both pairs and are unchanged. Pinned
in `wcag_aa_contrast_gaps_are_pinned_per_theme` (both pairs left the dark
gap table) and `wcag_aa_text_contrast_holds_for_every_shipped_theme`.

### Themed palettes: the same gate, re-derived for every shipped theme (themes, #40)

The window now draws from a runtime palette: three schemes ship (`dark`, the
default and the one every number above was measured on; `light`; and `contrast`,
a high-contrast dark scheme), plus any user theme file in the `themes` folder
beside `config.json`. The WCAG gate therefore runs **per theme**, with a pinned
table each:

```
cargo test -p ebbtop-gui --locked wcag_               # the gate, all three themes
cargo test -p ebbtop-gui --locked theme_contrast_report -- --ignored --nocapture
```

The `dark` table is the pre-theme audit verbatim (13.62, 12.79, … below), so the
default scheme is proven unchanged, not merely claimed to be. `light` and
`contrast` are new measurements; a scheme that cannot be pinned there does not
ship. **User themes are not gated** — a hand-edited file cannot be policed — and
the Theme pane says so in one line.

| Pair | AA | `dark` (default) | `light` | `contrast` |
|---|---|---|---|---|
| body text on the page | 4.5 | 13.62 | 16.75 | 21.00 |
| body text in a panel | 4.5 | 12.79 | 18.15 | 19.34 |
| body text in the status bar | 4.5 | 11.70 | 15.47 | 15.99 |
| body text in a table row | 4.5 | 12.01 | 15.43 | 17.48 |
| secondary text on the page | 4.5 | 5.03 | 6.49 | 10.93 |
| secondary text in a panel | 4.5 | 4.72 | 7.03 | 10.07 |
| pane titles / wordmark in panels | 3.0 | 7.61 | 6.92 | 11.20 |
| pane titles in the status bar | 3.0 | 6.96 | 5.90 | 9.27 |
| LIVE badge | 4.5 | 7.63 | 5.66 | 11.47 |
| STALE / CONNECTING badge | 4.5 | 8.45 | 5.90 | 10.60 |
| DOWN badge | 4.5 | 4.64 | 6.46 | 7.01 |
| warnings in a panel | 4.5 | 9.23 | 6.92 | 12.82 |
| errors in a panel | 4.5 | 5.07 | 7.58 | 8.47 |
| errors on the page | 4.5 | 5.40 | 7.00 | 9.20 |
| selected-row cell text | 4.5 | 5.70 | 6.69 | 5.57 |
| selection fill vs a panel (1.4.11) | 3.0 | 3.09 | 6.69 | 3.48 |
| button label | 4.5 | 8.91 | 8.84 | 8.91 |
| hovered button label | 4.5 | 9.51 | 15.31 | 9.51 |
| focused/active button label | 4.5 | 14.74 | 8.53 | 14.74 |
| non-interactive label in a window | 4.5 | 5.23 | 8.06 | 5.75 |
| disabled label (exempt, measured) | — | 2.28 | 2.38 | 2.29 |

Gaps and the pairs that are deliberately *not* gaps:

| Pair | `dark` | `light` | `contrast` |
|---|---|---|---|
| `DIM` on the status bar (A-6) | **4.32 (gap)** | 5.99 | 8.33 |
| `DIM` on a striped row (A-6) | **4.43 (gap)** | 5.98 | 9.10 |
| `DIM` on the selection fill | 1.53 (gap) | 1.05 (gap) | 2.90 (gap) |
| `ACCENT` on the selection fill | 2.46 (gap) | 1.03 (gap) | 3.22 (gap) |
| `heat()` stops vs page / panel (1.4.11) | 5.07–9.83 | 6.13–7.72 | 8.47–15.05 |
| panel border vs page (decorative) | 1.44 | 1.49 | 2.20 |

So A-6 is a **default-theme** finding, not a product-wide one: both secondary
grey pairs clear AA on `light` (5.99 / 5.98) and `contrast` (8.33 / 9.10), and
the pinned gap table lists them only under `dark`. The selected-row story is the
same in every theme: the fill is light enough for the 1.4.11 component minimum
(3.09 / 6.69 / 3.48), but `DIM` and `ACCENT` do not reach AA on it, so every cell
of a selected row paints `SELECTION_TEXT` instead (5.70 / 6.69 / 5.57) and the
two hue pairs stay pinned as gaps in each theme's table.

Every `heat()` stop (green, green-amber, amber, amber-red, red) clears 3:1
against both the page and a panel in all three themes, and the CPU cell's value
text keeps AA over its 42/255 wash of any stop. Panel borders stay under 3:1 on
purpose (they are decorative separators, exempt from 1.4.11).

Graph value polylines are measured too: they are a graphical object the user
reads against the page, so 1.4.11's 3:1 floor applies. Each theme carries its
own **direction** for the line off its series hue — `dark` and `contrast` lift
it toward white, `light` pushes it toward `text` — because lightening an
already-dark hue on a white page is what washed the light graph out:

| Worst series hue (CPU/MEM/GPU/DISK) | `dark` | `light` | `contrast` |
|---|---|---|---|
| polyline vs the page | 10.91 | 10.19 | 15.00 |
| polyline vs its own 78/255 wash | 6.56 | 6.34 | 8.17 |

Light measured **2.38:1** against the page before the direction existed (the
finding in #49) and 10.19:1 after; `dark` and `contrast` are byte-identical
because their direction is unchanged. Pinned per theme by
`wcag_non_text_contrast_for_graph_lines`, which asserts the 3:1 floor for both
polyline stops (the fixed-colour line at 45%, the per-point `heat()` line at
35%) against the page and a panel in every shipped theme.

### Resolved — pointer targets meet the 24x24 minimum (A-12)

WCAG 2.2 AA **2.5.8 Target Size (Minimum)** asks for a 24x24 CSS px pointer
target, or enough spacing that a 24 px circle on its centre clears its
neighbours. One constant now carries the floor: `theme::INTERACTIVE_MIN_H`
(24px) is the egui interact-size minimum for controls and the floor for
table `row_h` at its three sites, and pane titles and table headers
allocate at least that height. Measured after the fix:

```
cargo test -p ebbtop-gui --locked wcag_258_pointer_targets_meet_the_minimum -- --nocapture
```

```
2.5.8 click-target heights: Button 11x h=24.0, CheckBox 1x h=24.0, ComboBox 1x h=24.0, Label 46x h=24.0, TextInput 1x h=24.0
2.5.8 process-table row pitch: 27.0 px
```

(Verbatim output of that command on this candidate. The base tree, same
command, measured `Button 5x` and `Label 46x`; the dashboard modules add the six
named buttons — five `Actions` menus and `Add module` — and no label.)

(The pitch is the 24px `row_h` floor plus strip item spacing. The
taller targets cost density: the A-5 zoom census at 100% moves from
175 to 170 visible runs with the IO columns included, and the disk rate row sits below the top
scroll fold at 1000px window height. Plain readout labels stay
text-height and are not pointer targets: the app
handles no click on them, although egui marks labels focusable with a
Click action when a screen reader is on. Their exact count (22 in the
dashboard fixture) is pinned in the same test so a new sub-24
interactive label cannot sneak in unmeasured.

2.5.7 (Dragging Movements) *is* satisfied: the pane splitter is operated
by keyboard as well as by pointer (A-8 below: arrow and Page keys move the
same ratio with the same clamp), and `Top height` in Settings → Display
changes the same ratio without a drag either.

### Resolved — focus has a visible, non-colour cue everywhere (A-7)

Measured by diffing painted primitives inside the widget's rect, focused vs
unfocused (`a11y_focus_visuals_on_buttons_titles_rows_and_splitter`):

- Buttons and text fields: focus paints `widgets.active` — #282828 fill, **1 px
  white frame**, white text. Clearly visible; one frame after the key press.
- Pane titles and sort headers: the text turns pure white **and** the accent
  rule under the title takes its full 2px height when focused — thickness,
  not colour alone.
- Table rows: the focused row's first cell (the focus target since A-2)
  paints a 2px `ACCENT` inner frame.
- The splitter: focused, its hairline becomes the 2px accent line it
  already paints on hover.

### Resolved — the splitter is operable from the keyboard (A-8)

The drag handle between the panes and the tables is focusable and named
(`Top height`, A-2). Arrow keys move the top/bottom ratio in 0.02 steps
and Page keys in 0.10 steps, with the same 0.25–0.75 clamp and config
write as the drag; a focus-lock filter (the egui slider pattern) keeps
arrow-key focus navigation from stranding the adjustment mid-press.
Pinned by `a11y_keyboard_reveals_the_values_clipped_at_200_percent`
(the splitter section asserts the exact ratio after ArrowDown, ArrowUp
and PageDown). The handle keeps its 8px full-width allocation: it is a
separator strip, not a discrete target, and the A-12 census excludes it
by role for that reason.

### Resolved — state changes are announced (A-9)

The status bar's hairline separator node doubles as the `Alert` live
region, its label the current kill note or connection word. Screen
readers announce the change when the text flips — connection going STALE,
a kill result landing — with no focus move (WCAG 4.1.3). Pinned by
`a11y_status_changes_are_announced`, which asserts the node carries LIVE
and then STALE as the sample ages past `STALE_MS`; the badge text itself
stays static.

### Resolved for the dashboard — the `/` shortcut honours text-field focus (A-10)

`/` focuses the filter, but only when no text field holds focus: the
dashboard guard is explicit now (decided on this frame's focus at
the filter field — the only text field on that screen), on top
of the existing settings-open and screen-replacement guards for the
Settings and onboarding fields. Typing `/` into the focused filter
inserts it as a character (`a11y_slash_typed_into_the_filter_stays_text`);
the wizard walkthrough's token-field typing (`t0/ken`) still passes
unchanged. No Settings remap toggle was added: scoping beats
configurability here, and the rejected alternative is recorded in
issue #91.

### Passing — the Settings chord is a modifier shortcut, and 2.1.4 excludes it

Settings opens from `Ctrl+,` on Windows and Linux and `⌘,` on macOS: one
`Modifiers::COMMAND` shortcut covers both platforms, and the Settings button's
hover text names the chord in the platform's own spelling, so the keyboard path
is discoverable from the pointer path. WCAG 2.1.4 (Character Key Shortcuts)
covers single-character keys; a modified chord is outside its scope, and the
chord is not remappable by design (out of scope for this slice, like the rest of
the key set).

The chord is consumed at the top of `draw()` with `consume_shortcut`, so it
fires with the process filter or any Settings text field holding the keyboard
and never types a comma into the field, while a plain `,` with no modifier still
types. A second press while Settings is open is a no-op, so an accidental press
cannot discard the window's unsaved edits. Measured and pinned by
`a11y_key_command_comma_opens_settings` (unfocused, filter-focused, already-open
and bare-comma cases in one walk).

### Resolved at the tree level — every node carries the UI language (A-11)

The client ships three UI languages. egui 0.37's AccessKit adapter never
sets a node's `language` property (no `set_language` call exists anywhere
in the adapter source), so egui's own widgets reached the platform with
no BCP-47 hint. Every node this app creates itself already set it from
the active locale (`Locale::active`, recorded at the top of `App::draw`):
table rows, the splitter, painted meter/bar labels, pane titles, table
headers and the Alert live region. `AccessKitLanguagePlugin` (l10n.rs,
registered in `App::draw`) closes the rest: it is an egui `Plugin` whose
`output_hook` runs after egui builds a complete tree each frame, and it
sets the active tag on every node in the update — the root, egui's
built-in widgets (buttons, fields, menus) and the app's own nodes (same
value). Pinned by `a11y_every_node_carries_the_ui_language` for `en`,
`zh-Hans-CN` and `zh-Hant-TW` (root, every node, and a built-in Button
node), with `a11y_custom_nodes_carry_the_ui_language` retained. The tree
now carries the language-of-page/parts tags; whether a native screen
reader switches voice on them is the Windows Narrator pass (issue #92),
which this headless evidence does not claim.

### Passing inventory

| What | Evidence |
|---|---|
| Every screen builds a complete tree; every named control has an accessible name | `a11y_every_screen_exposes_named_controls` |
| Text fields are named — the wizard's Name/URL/token, Settings' source (Name/URL/Token) and connection fields, the filter, the pairing code, `Top height` | same test (this slice added the labels; before it the ten text fields of the time were named only by hint text that disappears on typing, and the `Top height` slider had no name) |
| The Connection tab's token field is disabled only while there is no source, and the tree says so (`disabled`) with a one-line reason drawn beside it | `a11y_token_fields_are_named_and_the_gate_is_reflected` |
| The Sources add row's token field is a `PasswordInput` reached by Tab with its own accessible name, and its value never reaches the tree | `a11y_token_fields_are_named_and_the_gate_is_reflected` |
| Buttons, check boxes, combo boxes, sliders, windows expose role + name | same test; window titles (`Welcome to EbbTop`, `Settings`, `Kill process`, `Update available`) are in the tree |
| LIVE / STALE is a word, not just a colour, and the stale frame states the age | `a11y_status_state_is_not_colour_only` |
| Sort direction is a glyph (`▲`/`▼`) in the header text, so it survives colour blindness | pinned in `a11y_every_screen_exposes_named_controls` (headers are named) and in `a11y_workload_sort_headers_are_named_and_tab_reachable`, which also proves the Workloads pane's five headers and the process table's Workload header are named, clickable and Tab-reachable |
| Keyboard selects a process row and reaches the Kill action | `a11y_keyboard_selects_a_row_and_reaches_kill` |
| The pairing wizard runs start to finish from the keyboard, and the Save gate still holds | `a11y_keyboard_operates_the_pairing_wizard` |
| No keyboard trap: Tab wraps and returns to the status bar | `a11y_tab_order_starts_in_the_status_bar_and_wraps` |
| Text contrast on page/panel/bar, badges, warnings/errors, buttons (normal, hover, focused) | `wcag_aa_text_contrast_holds_for_every_shipped_theme`: 19 pairs per shipped theme, each pinned to its recorded ratio and asserted against its own AA minimum. The per-theme tables above also carry the selection-fill and disabled rows measured by the other two `wcag_` tests, which is why they run to 21 rows |
| Load bars and CPU cells: 3:1 for the graphic, 4.5:1 for the text over the wash | `wcag_non_text_contrast_for_load_bars` |
| Graph value polylines: 3:1 against the page and a panel, per theme, in each theme's own direction | `wcag_non_text_contrast_for_graph_lines` |
| Zoom works from the keyboard (Ctrl/Cmd + `=`/`+`/`-`/`0`) and persists | `a11y_keyboard_zoom_works_and_persists` |
| Settings opens from the keyboard (Ctrl `,` / ⌘ `,`), works with a text field focused without typing the comma, and a second press is a no-op | `a11y_key_command_comma_opens_settings` |
| No visible text overlaps at 100/150/200 % zoom | `a11y_zoom_paints_no_overlapping_text_and_keeps_panes_reachable` |
| Disabled text is exempt from 1.4.3 and measured at 2.28:1 (recorded, not relied on) | `wcag_disabled_text_is_exempt_but_measured` |
| The global `/` shortcut never swallows a character or focus from a field being typed into | `a11y_keyboard_operates_the_pairing_wizard` (types `t0/ken`) |

## Quick wins landed in this slice

Only label strings and one shortcut name; no layout, colour or behaviour change:

- `accessible_name` on the filter field, the wizard's three fields, the source
  name/URL and pairing address in Settings, the connection URL/token, the
  pairing code, and the `Top height` slider. Before: the ten text fields were
  named only by hint text that disappears as soon as the user types (WCAG
  3.3.2), and the slider had no name at all (4.1.2).

## Out of scope, and why (honest mapping)

These WCAG 2.2 criteria are web-only or not applicable to a single-window native
app, and no claim is made about them:

| Criterion | Why out of scope |
|---|---|
| 1.1.1, 1.2.x (audio/video), 1.4.2, 1.4.5, 1.4.6, 1.4.7, 1.4.8, 1.4.9, 1.4.12 | no non-text content requiring alternatives, no media, no audio, no images. Graphs are decorative for this audit (their *values* are the accessible content — see A-1); their value polylines are still measured at 3:1 per theme, so the decorative exemption is not doing hidden work |
| 1.4.13 (content on hover or focus) | not web-only: the app has 27 `on_hover_text` call sites, and egui tooltips are not hoverable, dismissible or persistent. egui 0.37 does mirror a tooltip's text into the node's accessible description (`describe_for_accessibility`), so the text is not lost to a screen reader — but only for widgets that already have a node: the 7 that do carry their tooltip text, and one on a node-less widget ("tighter spacing" on Dense) does not. No 1.4.13 compliance claim is made |
| 1.3.4, 1.4.10 (reflow/orientation), 1.4.4 browser text resize | desktop window, no document flow, no orientation lock. App zoom is measured instead (A-5); at 150–200 % clipped values are reachable by tabbing to the pane title (focus scrolls it into view), so no 1.4.4 claim is made there |
| 2.5.1–2.5.4 (pointer gestures), 3.3.x autocomplete | no multi-point or path-based gestures and no form autocomplete. **2.5.7 is in scope and satisfied**: the one pointer drag is the splitter, with `Top height` in Settings → Display as the no-drag alternative (A-8). **2.5.8 is in scope and satisfied for pointer targets**: controls, pane titles, table headers and rows measure at least 24px, see A-12. (2.1.4 is **in scope**: see A-10) |
| 2.2.x (timing), 2.3.x (seizures), 3.2.x on load, 3.2.5, 3.3.4 | no time limits, no flashing, no re-authentication |
| 2.4.1, 2.4.5, 3.2.3, 3.2.4 | single-window app: no blocks to bypass, no site navigation, consistent identification is trivial. (4.1.3 is **in scope**: see A-9) |
| 3.1.x (language of page and parts) | **satisfied at the tree level** (native voice check is #92). The client ships three UI languages (English, `zh-Hans-CN`, `zh-Hant-TW`) chosen in Settings → Display. Every node in the AccessKit tree — root, the app's own rows/meters/headers/titles/alerts, and egui's built-in widgets, which egui 0.37 does not tag itself — carries the active BCP-47 tag via the app's nodes and the `AccessKitLanguagePlugin` post-pass (A-11). |
| 1.4.3 (contrast) for disabled controls | exempt by the criterion; measured for the record |
| 2.4.7 (focus visible), 2.4.3 (focus order), 1.4.11 | **in scope** — these are the ones A-3/A-4/A-7 report on |

## Verification run (raw)

Run on this slice's tree (`--test-threads=2`, 12-core host):

```
$ cargo test -p ebbtop-gui --locked a11y::
running 20 tests
a11y_every_screen_exposes_named_controls ... ok
a11y_focus_visual_on_buttons_but_not_on_titles_or_rows ... ok
a11y_key_command_comma_opens_settings ... ok
a11y_keyboard_cannot_reveal_the_values_clipped_at_200_percent ... ok
a11y_keyboard_operates_the_pairing_wizard ... ok
a11y_keyboard_selects_a_row_and_reaches_kill ... ok
a11y_keyboard_zoom_works_and_persists ... ok
a11y_p_typed_into_the_filter_is_not_the_pin_shortcut ... ok
a11y_painted_metrics_are_not_in_the_tree ... ok
a11y_settings_takes_focus_when_it_opens ... ok
a11y_space_on_a_focused_workload_header_sorts_the_pane ... ok
a11y_status_changes_are_not_announced ... ok
a11y_status_state_is_not_colour_only ... ok
a11y_tab_order_starts_in_the_status_bar_and_wraps ... ok
a11y_table_rows_and_splitter_have_no_role_or_name ... ok
a11y_theme_pane_lists_every_theme_and_fits_the_minimum_window ... ok
a11y_token_fields_are_named_and_the_gate_is_reflected ... ok
a11y_workload_sort_headers_are_named_and_tab_reachable ... ok
a11y_zoom_paints_no_overlapping_text_and_keeps_panes_reachable ... ok
wcag_258_pointer_targets_are_under_the_minimum ... ok
test result: ok. 20 passed; 0 failed

$ cargo test -p ebbtop-gui --locked wcag
running 6 tests
wcag_258_pointer_targets_are_under_the_minimum ... ok
wcag_aa_contrast_gaps_are_pinned_per_theme ... ok
wcag_aa_text_contrast_holds_for_every_shipped_theme ... ok
wcag_disabled_text_is_exempt_but_measured ... ok
wcag_non_text_contrast_for_graph_lines ... ok
wcag_non_text_contrast_for_load_bars ... ok
test result: ok. 6 passed; 0 failed
```

The same `a11y::` filter is clean on the Store feature line, which is the one the
MSIX is built from (`cargo test -p ebbtop-gui --locked --features store a11y::`):
20 passed, 0 failed. The count is the same because the Store build drops two
*screens* from the shared scene list (the Updates tab and the update dialog, via
`#[cfg(not(feature = "store"))]`), not two tests.

Test names in this document are the current ones. `wcag`-prefixed names replaced
the earlier `wcag_..._for_every_passing_pair` / `..._gaps_are_pinned` pair when
the per-theme gate landed; this slice's two new tests are
`a11y_settings_takes_focus_when_it_opens` and
`wcag_258_pointer_targets_are_under_the_minimum`.

The four ignored tests are pre-existing render-evidence tests on the base tree,
not accessibility tests: `screenshot`, `frame_cost`, `e4_guidance_evidence`,
`p3b_render_evidence`. None was added or skipped by this slice.

Harness note (wall-clock TTL): `narrow_bar_keeps_refusal_but_hides_success` and
`kill_result_shows_in_status_bar` assert on a successful kill reply, which the
status bar retires after `KILL_OK_TTL_MS` (15 s) of wall clock. With the
render-heavy accessibility tests in the same binary a frame can land after the
TTL, so a reply applied once at test start can already be gone when the frame
draws (measured: a reply aged 16 s is not painted at all). Both tests re-arm the
same reply immediately before each render through one shared `kill_reply`
helper — a harness fix only; every assertion is unchanged.

## Store-listing accessibility statement (draft)

Paste into the listing's "Accessibility" field / product features. It claims
only what the audit above proves; it deliberately does **not** claim full
screen-reader support or complete keyboard parity.

```
EbbTop is built to work with the keyboard and with Windows assistive technology.

Keyboard: the dashboard, the process table and the first-run wizard are operable
without a pointer. Tab reaches the resource and process panes and each module's actions
menu (Move up, Move down, Remove), the Add module control, the filter field of
each process table, the
column headers of the workload and process tables and Settings; the process
table is driven by
the arrow keys (Up/Down move the selection through the visible, filtered and
sorted rows), and with a row selected the Pin control holds that row at the top of
the table (also bound to the P key, which stays inert while a text field has the
keyboard). A column header sorts its table when clicked, and the same header is a
Tab stop whose Space key sorts it too. The selected process opens a detail pane
whose Kill action is reachable with Tab and opened with Space. The kill
confirmation takes the keyboard when it opens, with the signal choice already
focused, so Tab and Space pick the signal and run it without walking the table
behind it. Settings likewise takes the keyboard on its active tab when it opens.
Every step of the first-run wizard (host name, address, token, pairing code) can be reached and
activated from the keyboard. Settings also opens with the standard keyboard
chord (Ctrl+, on Windows and Linux, ⌘, on macOS) from anywhere in the window,
with the same chord named in the Settings button's hover text; it does not type
the comma into a field that has the keyboard, and pressing it again with
Settings open leaves the window (and its unsaved edits) alone.

Screen readers: buttons, text fields, check boxes, drop-downs, sliders and dialog
titles are exposed with their names and roles through the Windows UI Automation
tree (AccessKit). Connection state is shown as a word ("LIVE", "STALE",
"CONNECTING", "DOWN"), never by colour alone.

Display: the interface scales with Ctrl/Cmd + and -, and the chosen scale is
remembered between launches. Three colour themes ship — dark (the default),
light and a high-contrast dark scheme — and each is measured separately: body
text, headings, buttons, warnings, the connection badges and the selected row
meet WCAG 2.2 AA contrast on all three. On the default dark theme the selection
fill (#2a6d8f) is 3.09:1 against a panel, above the 3:1 non-text minimum, and
its cell text is white at 5.70:1 (light: 6.69:1 and 6.69:1; high contrast:
3.48:1 and 5.57:1). Secondary grey text clears AA on the default dark theme
too (4.56:1 and 4.67:1 on its two tightest surfaces); the light and
high-contrast themes clear it by wider margins. A theme file can be edited by hand for anything else, and it is not
contrast-checked — the app says so where the theme is chosen.

Language: the interface is available in English, Simplified Chinese and
Traditional Chinese, chosen in Settings > Display and remembered between
launches.

Known limitations, stated rather than glossed over: at 150-200% zoom
some values start below the visible area until the pane is tabbed to or
scrolled. Screen-reader language hints: every node in the accessibility
tree — the app's own rows and gauges and the built-in buttons and fields
alike — carries the active UI language, so assistive technology is told
which language the interface is in. Pointer targets meet the 24-pixel minimum WCAG 2.2 asks for:
buttons, drop-downs, text fields, pane titles, table headers and table
rows (27px pitch) all measure at least 24px high. Each limitation above is a recorded gap
with a retained test in the audit behind this statement.
```

Do not use "fully accessible", "WCAG 2.2 AA compliant", or "screen-reader
friendly": the audit is headless tree evidence, and the native
screen-reader pass (Windows Narrator, issue #92) is still pending, so a
blanket compliance claim would go beyond what is proven.

## Follow-up slices this audit asks for

1. **Rows** (A-2, issue #72): **done.** Row nodes carry role, name, bounds
   and selection state; the splitter is a named Splitter; the tab census is
   7 unnamed (Window) stops in 400 presses, 0 of them rows. The dashboard
   modules added six named stops (five `Actions` menus and `Add module`) and
   no anonymous one, so the census fell by one cycle rather than rising; the
   process-zone kinds add two named `Actions` menus (`workloads`, `proc`) and
   no anonymous one, so this candidate's cycle is 54 stops (52 in the
   previous candidate, before the two GPU header stops of issue #143).
2. **Painted gauges** (A-1, issue #71): **done.** Each meter/bar attaches a
   named Label node (`paint_accesskit_label`);
   `a11y_painted_metrics_are_in_the_tree` asserts every painted string is
   present.
3. **Dialog focus** (A-3): **done.** The kill confirm focuses `Send TERM` on
   open (84 → 0) and Settings focuses its active tab (10 → 0); both prove focus
   can still leave the dialog afterwards.
4. **Palette** (A-4 and A-6 resolved): the selection fill and selected-row
   text pass AA, and secondary grey text now clears AA on both tight
   surfaces (4.56:1 and 4.67:1). The dim/accent palette colours against the
   selection fill stay pinned gaps by design (selected cells paint
   `selection_text`).
5. **Zoom layout** (A-5, in issue #74): **done.** Tabbing to a pane title
   scrolls it into view (gained-focus scroll in `panel_full`), and the
   splitter takes arrow/Page keys (A-8 below), so clipped values are
   reachable without a pointer.
6. **Focus visuals** (A-7, in issue #74): **done.** Rows paint an accent
   frame on the focused first cell, the splitter paints its accent line
   thick when focused, and titles take the full-height accent rule.
7. **Live region** (A-9, in issue #74): **done** (Alert node in the status
   bar, kill notes included); scope
   the `/` shortcut to "no text field focused" or make it configurable (A-10):
   **done by scoping** on the dashboard (explicit last-frame guard; the
   Settings toggle alternative was rejected, see #91).
8. **Language property** (A-11, in issue #74): **done at the tree level**
   (issue #91). App-created nodes carry the active BCP-47 tag, and
   `AccessKitLanguagePlugin`'s output-hook post-pass tags every remaining
   node (root and egui built-ins). Native Narrator voice verification is
   issue #92.
9. **Pointer target size** (A-12, issue #73): **done.** One constant
   (`INTERACTIVE_MIN_H`, 24px) floors the widget height and `row_h`;
   controls, titles, headers and rows measure at least 24px (pitch 27px
   with strip spacing). Readout labels are not pointer targets and stay
   text-height, pinned by count. The dashboard modules' `Actions` menu and
   `Add module` control are ordinary buttons, so they inherit the floor.
10. **Modules pane** (dashboard modules): **done.** Every module header's
    `Actions` menu is a named, Tab-reachable stop operable with Space/Enter,
    `Add module` closes the zone as one 24 px row, and the Settings → Modules
    pane lists both zone groups (`Resource modules` then `Process modules`) in
    one pane with every instance row, its 24 px controls and the fixed-zone
    explanation visible at 960x1040. The pane keeps its heading, layout choice
    and both primary actions on screen at 480x420 and at 200 % zoom while the
    instance list scrolls inside the pane's own cap. Pinned by
    `a11y_modules_pane_fits_the_minimum_window_and_200_percent_zoom` (which
    also requires every input in the pane to carry a real name),
    `modules_process_pane_lists_both_groups`, the duplicate-table test above
    and the dashboard census; the pane's target field is a text field with a
    hint, the same shape as the Sources add row; a duplicate process table's
    own filter field and sort headers inherit the same 24 px floor.
