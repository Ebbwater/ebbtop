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
| Settings: Sources / Display / Theme / Connection / Updates | one source |
| Kill confirm dialog | pid 4242, `hottest-proc` |
| Update dialog | `v99.7.0` available |

The tree is what egui hands a platform adapter: `Context::enable_accesskit()`
plus `FullOutput::platform_output.accesskit_update`. No test drives a pointer
unless it says so; the audit is about what a keyboard and a screen reader get.

```
cargo test -p ebbtop-gui --locked a11y::      # 20 tests
cargo test -p ebbtop-gui --locked wcag        #  6 tests
```

`wcag_258_pointer_targets_are_under_the_minimum` matches both filters: it is a
WCAG measurement (so `wcag`) that needs the AccessKit frame walker (so it lives
in the a11y module).

## Findings by severity

### Blocker — a screen reader cannot read the dashboard's numbers (A-1)

`w::meter` and `w::cpu_bar_cell` paint their label and value with
`painter.galley`, which never creates an AccessKit node, so the resource panes
are silent: per-core CPU (C0…C11 and their %), load average, GPU load, VRAM,
memory/swap totals, disk usage, network rate, and every row's CPU% cell.

Measured inventory (36 distinct strings painted, absent from the tree):

```
cargo test -p ebbtop-gui --locked a11y_painted_metrics_are_not_in_the_tree
```

```
"0.1", "1.0 GiB / 4.0 GiB", "1.0 GiB / 8.0 GiB", "11%", "12.0 GiB / 32.0 GiB",
"127.5", "18%", "25%", "32%", "37%", "39%", "4%", "46%", "512 GiB / 1.0 TiB",
"69%", "76%", "83%", "87.5", "90%", "97%", "C0"…"C11", "Load", "Swap", "Used",
"VRAM"
```

Everything drawn through egui widgets *is* exposed (labels, pane titles, table
cells, badges, dialog text), so the gap is confined to the two painted widgets.
Fix: expose each meter/bar as a named node (`Context::accesskit_node_builder`,
`Role::Label`/`Meter`, `set_label`/`set_numeric_value`) or wrap the text in a
`Label` the way the rest of the UI does. The test flips from "absent" to
"present" when the values are exposed.

### Blocker — table rows are anonymous, unlocated, and dominate the tab order (A-2)

`egui_extras::TableRow` reports nothing: the row `Ui` senses clicks (so it is
focusable and clickable) but the node has role `GenericContainer`, no name and
**no bounds** (`Rect::NOTHING`). A screen reader announces "group" with nothing
else; UIA has no rectangle to hit-test or highlight. The workload roll-up rows
and the process rows fail the same way.

```
cargo test -p ebbtop-gui --locked a11y_table_rows_and_splitter_have_no_role_or_name
```

The same node class is what Tab walks through, so the tab order is the table: over
400 Tab presses, **319 land on unnamed nodes, 314 of them table rows** (80 %).
The census is pinned in the retained test, which prints it with `--nocapture`:

```
$ cargo test -p ebbtop-gui --locked a11y_tab_order_starts_in_the_status_bar_and_wraps -- --nocapture
tab census: 319/400 unnamed stops, 314 of them table rows (wrap at press 143)
```

Documented tab order (dashboard, no selection), 13 named stops before the table:

1. `Settings` 2. `Dense` 3. `5m` 4. `60s` 5. pane title `v cpu · <model>`
6. `v gpu · <model>` 7. `v mem` 8. `v disk` 9. `v net` 10. network-interface
picker `ComboBox` (shows the fixture NIC) 11. `log scale` check box 12. the
splitter (anonymous, see A-8) 13. `v workloads` (its hover text and AccessKit
description explain the RSS-sum accounting), then the
workload rows, that pane's five sort headers (the two memory headers carry the
same explanation), the filter field, the
process table's sort headers and
every visible process row. The disk picker (`ComboBox`, per-volume) only appears
when the host reports more than one volume, so the one-disk fixture never renders
it.

With a selection the detail pane appears before the table, so `v proc-detail` is
stop 13 and `Kill` is stop 14 (`Tab` index 13).

Fix (structural, not in this slice): give rows `Role::Row`/`Cell`, a name from
the row's text, selection state, bounds, and a row focus model
(`set_active_descendant` on a `Grid`/`Table` container is the UIA-friendly
shape).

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

### Major — at 150 %/200 % zoom the memory/disk panes start clipped, and the keyboard cannot recover them (A-5)

The top panes are laid out in a height-capped scroll area; at increased zoom the
content is taller than the cap and the first paint loses it:

```
cargo test -p ebbtop-gui --locked a11y_zoom_paints_no_overlapping_text_and_keeps_panes_reachable -- --nocapture
```

```
zoom census (visible, clipped): [(1.0, (175, 1)), (1.5, (88, 9)), (2.0, (66, 17))]
```

| Zoom | Visible text runs | Fully clipped | Overlapping |
|---|---|---|---|
| 100 % | 175 | 1 | 0 |
| 150 % | 88 | 9 (`Used`, `Swap`, `nvme0n1`, their values) | 0 |
| 200 % | 66 | 17 (`Load`, `VRAM`, mem/swap/disk totals) | 0 |

The census is pinned exactly in that test (`Frame::text_census`), so a layout
change that moves these numbers must update the table.

No text overlaps at any zoom, and the **mouse wheel** reveals the clipped values
(asserted in the same test). Keyboard-only recovery does not work, so this audit
makes no 1.4.4 claim for keyboard users: with `v mem`, `v disk` or `log scale`
focused, `ArrowDown`/`PageDown`/`End`/`Space`/`ArrowUp`/`PageUp` never reveal
`Used`, nor do the global `PageDown`/`End`/`ArrowDown` keys, and the splitter that
sizes the panes is drag-only (A-8). Pinned by the retained test below:

```
$ cargo test -p ebbtop-gui --locked a11y_keyboard_cannot_reveal_the_values_clipped_at_200_percent -- --nocapture
keyboard-scroll probe: Tab stop 7 = v mem; 6 keys never reveal Used
keyboard-scroll probe: Tab stop 8 = v disk; 6 keys never reveal Used
keyboard-scroll probe: Tab stop 11 = log scale; 6 keys never reveal Used
```

So at 150–200 % zoom a keyboard-only user cannot read the memory/disk/network
values at all, and the first paint of the most important numbers is empty at
150 %. Fix (structural, follow-up): per-pane keyboard scrolling or reflow at
scale, plus arrow-key handling on the splitter, so the numbers are reachable
without discovering the inner scroll area or owning a pointer.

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

### Blocker for a 2.2 claim — every pointer target is under 24x24 (A-12)

WCAG 2.2 AA **2.5.8 Target Size (Minimum)** asks for a 24x24 CSS px pointer
target, or enough spacing that a 24 px circle on its centre clears its
neighbours. The app's interactive minimum is the monospace text height plus
padding, so nothing reaches it:

```
cargo test -p ebbtop-gui --locked wcag_258_pointer -- --nocapture
```

```
2.5.8 click-target heights: Button 4x h=20.0, CheckBox 1x h=20.0,
  ComboBox 1x h=20.0, Label 42x h=17.0, TextInput 1x h=20.0
2.5.8 process-table row pitch: 22.1 px
```

| Target class | Measured | Floor |
|---|---|---|
| Buttons, check boxes, drop-downs, text inputs | 20.0 px high | 24 |
| Clickable sort headers (`Label`, `Sense::click`) | 17.0 px high | 24 |
| Process / workload table rows (`row_h` = 15.1 + 4.0) | 22.1 px pitch | 24 |

This is one constant, not 200 call sites: `row_h` is
`ui.text_style_height(&egui::TextStyle::Monospace) + 4.0` at three sites, and the
widget height comes from the same style. The audit previously exempted 2.5.x as
"no touch targets", which does not apply: 2.5.8 is about the pointer, and every
control here is a pointer target. Pinned by
`wcag_258_pointer_targets_are_under_the_minimum`, which prints the census and
asserts both the 20 px widget height and the 22.1 px pitch, so raising the
minimum flips it rather than leaving a stale claim.

2.5.7 (Dragging Movements) *is* satisfied: the pane splitter is drag-only
(A-8), but `Top height` in Settings → Display changes the same ratio without a
drag, which is the alternative the criterion asks for.

### Minor — focus indication is missing on rows and the splitter, colour-only on titles (A-7)

Measured by diffing painted primitives inside the widget's rect, focused vs
unfocused (`a11y_focus_visual_on_buttons_but_not_on_titles_or_rows`):

- Buttons and text fields: focus paints `widgets.active` — #282828 fill, **1 px
  white frame**, white text. Clearly visible; one frame after the key press.
- Pane titles and sort headers: the only change is the text turning pure white.
  Visible, but a colour-only cue on a header that already reads as a link
  (WCAG 1.4.1 is satisfied only because the cue is not the *sole* affordance —
  the same control is named and activatable — but it is weak).
- Table rows: **nothing changes**. Tab lands on a row and the pixels are
  identical.
- The splitter (A-7b): focusable, and it paints the same hairline focused or not.

Fix: a focus visual for rows and the splitter (2 px `ACCENT` inner frame on the
focused row is the cheapest; the splitter needs arrow-key handling as well).

### Minor — the splitter cannot be operated from the keyboard (A-8)

The 8 px drag handle between the panes and the tables senses drag only. It is
focusable (`Role::Unknown`, unnamed) but has no arrow-key handling, so the
top/bottom ratio can only be changed with a pointer. `Top height` in Settings →
Display is the keyboard-reachable equivalent and is now named; that is the
workaround to document until arrow handling lands.

### Minor — state changes are drawn, not announced (A-9)

The connection badge, the kill result and the update prompt are plain static
text: the tree carries no `Alert`/live node and focus never moves to them, so a
screen-reader user is not told that a connection went STALE or that a kill was
refused (WCAG 4.1.3). Pinned by `a11y_status_changes_are_not_announced`; the
fix is a live/alert node (or a focus move) when the state changes.

### Minor — one global single-key shortcut, and no way to remap it (A-10)

`/` focuses the filter from anywhere in the window (WCAG 2.1.4 wants such a
shortcut to be remappable or limited to the focused component). Measured safe,
which is why this is minor rather than a failure: typing `/` into a focused
field does **not** steal the character or the focus — the wizard walkthrough
types `t0/ken` into the token field and asserts both. Fix: honour the shortcut
only when no text field has focus, or add a Settings toggle.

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

### Minor — no language hint reaches the screen reader (A-11)

The client ships three UI languages, but egui 0.37's AccessKit adapter never
sets a node's `language` property (no `set_language` call exists anywhere in the
adapter source), so the tree carries no BCP-47 hint in any locale. A screen
reader therefore reads Chinese text with whatever voice the user has active,
which is the exact case WCAG 3.1.2 covers. This is wiring egui does not offer
today; the fix is an egui-side change or a post-pass over the update before it
reaches the platform adapter. No 3.1.1/3.1.2 claim is made in the listing.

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
| 1.3.4, 1.4.10 (reflow/orientation), 1.4.4 browser text resize | desktop window, no document flow, no orientation lock. App zoom is measured instead (A-5); at 150–200 % the clipped values are reachable only with the mouse, so no 1.4.4 claim is made there |
| 2.5.1–2.5.4 (pointer gestures), 3.3.x autocomplete | no multi-point or path-based gestures and no form autocomplete. **2.5.7 is in scope and satisfied**: the one pointer drag is the splitter, with `Top height` in Settings → Display as the no-drag alternative (A-8). **2.5.8 is in scope and NOT satisfied**: every pointer target is under 24x24, see A-12. (2.1.4 is **in scope**: see A-10) |
| 2.2.x (timing), 2.3.x (seizures), 3.2.x on load, 3.2.5, 3.3.4 | no time limits, no flashing, no re-authentication |
| 2.4.1, 2.4.5, 3.2.3, 3.2.4 | single-window app: no blocks to bypass, no site navigation, consistent identification is trivial. (4.1.3 is **in scope**: see A-9) |
| 3.1.x (language of page and parts) | **not out of scope any more, and not satisfied.** The client ships three UI languages (English, `zh-Hans-CN`, `zh-Hant-TW`) chosen in Settings → Display, but egui 0.37's AccessKit adapter never sets the `language` property on any node (`grep -rln set_language $CARGO_HOME/registry/src/*/egui-0.37.0/src/` returns nothing), so a screen reader is given no language hint in any locale and reads Chinese text with whatever voice is active. Recorded as gap A-11 for a later slice; no 3.1.1/3.1.2 claim is made. |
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
without a pointer. Tab reaches the resource panes, the filter, the column headers
of the workload and process tables and Settings; the process table is driven by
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
3.48:1 and 5.57:1). Also on the default dark theme, two pairs of secondary grey
text sit just under the bar (4.3-4.4:1); the light and high-contrast themes
clear them. A theme file can be edited by hand for anything else, and it is not
contrast-checked — the app says so where the theme is chosen.

Language: the interface is available in English, Simplified Chinese and
Traditional Chinese, chosen in Settings > Display and remembered between
launches.

Known limitations, stated rather than glossed over: the process table's rows are
not yet announced individually by screen readers (the row data is read cell by
cell), the painted resource gauges (per-core CPU, memory/swap/disk totals, GPU
and network values) are not yet exposed to screen readers, and at 150-200% zoom
the memory and disk panes keep some values below the visible area, where only a
mouse-wheel scroll reaches them. A change of state (a connection going STALE, a
kill being refused) is not announced automatically, and no language hint is
passed to the screen reader, so a reader may use the wrong voice for Chinese
text. Controls are drawn compact: buttons, drop-downs and table rows are about
20 to 22 pixels high, under the 24-pixel pointer target WCAG 2.2 asks for, so
this app does not claim that criterion. Each limitation above is a recorded gap
with a retained test in the audit behind this statement.
```

Do not use "fully accessible", "WCAG 2.2 AA compliant", or "screen-reader
friendly" until A-1 and A-2 are fixed: with the gauges and the table rows
invisible to a reader, a blanket compliance claim would be false.

## Follow-up slices this audit asks for

1. **Rows** (A-2, issue #72): role, name, selection state, bounds and a focus
   model for process and workload rows; delete
   `a11y_table_rows_and_splitter_have_no_role_or_name`.
2. **Painted gauges** (A-1, issue #71): expose meter values as nodes; flip
   `a11y_painted_metrics_are_not_in_the_tree`.
3. **Dialog focus** (A-3): **done.** The kill confirm focuses `Send TERM` on
   open (84 → 0) and Settings focuses its active tab (10 → 0); both prove focus
   can still leave the dialog afterwards.
4. **Palette** (A-4 and A-6 resolved): the selection fill and selected-row
   text pass AA, and secondary grey text now clears AA on both tight
   surfaces (4.56:1 and 4.67:1). The dim/accent palette colours against the
   selection fill stay pinned gaps by design (selected cells paint
   `selection_text`).
5. **Zoom layout** (A-5, in issue #74): per-pane keyboard scrolling or reflow at scale, and
   arrow-key operation of the splitter (A-8), so the values clipped at 150–200 %
   are reachable without a pointer.
6. **Focus visuals** (A-7) and **splitter keys** (A-8), in issue #74.
7. **Live region** (A-9, in issue #74) on connection-state and kill-result changes; and scope
   the `/` shortcut to "no text field focused" or make it configurable (A-10).
8. **Language property** (A-11, in issue #74): get the active BCP-47 tag onto the tree so a
   screen reader switches voice with the UI language. Needs an egui-side change
   or a post-pass over the AccessKit update.
9. **Pointer target size** (A-12, issue #73): raise the interactive minimum to 24 px (one
   constant: the widget height and `row_h`), or record 2.5.8 as a named gap and
   stop implying WCAG 2.2 AA for pointer use.
