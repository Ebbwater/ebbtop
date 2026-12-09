# EbbTop 0.5.0

Dashboard gauges expose their values to screen readers, and secondary text
is easier to read in the default dark theme.

- **Dashboard readings and process CPU percentages.** Painted gauges and
  process-table CPU bars now expose text through AccessKit. This includes
  per-core CPU, load, memory and swap, disk usage, GPU load and VRAM, and
  network rates. See [the accessibility audit](accessibility-audit.md). (#103)
- **Dark-theme contrast.** Secondary text is lighter, including on the
  status bar and striped rows. It now meets WCAG AA contrast for normal
  text on the measured dark-theme backgrounds. (#102)
- **Legacy connection migration.** A `config.json` still holding the
  single-`url` shape written before sources were a list opens as one source:
  its URL and full scope are preserved, so the monitor tries exactly the
  address the config named, and its display name is deterministic for that
  address (the URL's host, or `host-lab` when it is the loopback default this
  build ships). The token for a source that an older build named by its default host name
  was stored in the OS credential store under that name, which this build no
  longer uses, so that source reports `no token saved` in Settings >
  Connection. Select the migrated connection and enter its existing token
  once; do not pair again, which can add a duplicate source. The old
  credential-store entry is left in place,
  never read or deleted, so nothing is lost; it is simply orphaned. This is a
  one-time step per host, not a repeated prompt. Covered by
  `legacy_single_url_config_yields_a_usable_source` and
  `first_generation_default_url_migrates_to_a_sensible_name` in
  `crates/ebbtop-gui/src/store.rs`. (#101)
- **Keyboard operation and visible focus.** Process and workload rows are
  named for screen readers and take focus in their first cell. Arrow and
  Page keys move the pane splitter, tabbing to a pane title scrolls its
  clipped values into view at 150-200% zoom, rows, titles and the splitter show a visible
  focus frame, and connection-state and kill-result changes are announced.
  See [the accessibility audit](accessibility-audit.md). (#104)
- **Pointer target size.** Buttons, drop-downs, text fields, pane titles,
  table headers and table rows (27px pitch) now measure at least 24 pixels
  high, the WCAG 2.2 minimum. (#104)
- **Per-process IO rates.** Agents on Linux report per-process disk read
  and write rates (block-layer bytes) in sortable columns; a counter that
  cannot be read shows as unavailable, never zero. Older agents report no
  IO rates until updated. (#104)
- **Microsoft Store listing automation.** The publisher prepares a draft,
  copies the localized What's new text and listing images from this repo,
  and reads back the listing before submitting it. The 0.4.4 Store status
  and publication procedure are recorded in the release docs. (#83, #100)

Existing agents and tokens remain compatible: an older agent renders
everything except the per-process IO rates, which appear once it is updated.
