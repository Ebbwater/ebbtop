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
- **Legacy connection migration.** The app recognizes the original default
  connection by its URL format and preserves its saved credential. The
  desktop binary no longer embeds the old default host address. (#101)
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
- **Research.** The usability study materials are ready for recruitment.
  The encrypted pairing transport decision is documented for future
  implementation. (#105, #107)

Existing agents and tokens remain compatible: an older agent renders
everything except the per-process IO rates, which appear once it is updated.
