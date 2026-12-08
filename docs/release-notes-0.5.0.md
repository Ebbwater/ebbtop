# EbbTop 0.5.0

Dashboard gauges expose their values to screen readers, and secondary text
is easier to read in the default dark theme.

- **Dashboard readings and process CPU percentages.** Painted gauges and
  process-table CPU bars now expose text through AccessKit. This includes
  per-core CPU, load, memory and swap, disk usage, GPU load and VRAM, and
  network rates. Individual process rows still have accessibility limits.
  See [the accessibility audit](accessibility-audit.md). (#103)
- **Dark-theme contrast.** Secondary text is lighter, including on the
  status bar and striped rows. It now meets WCAG AA contrast for normal
  text on the measured dark-theme backgrounds. (#102)
- **Legacy connection migration.** The app recognizes the original default
  connection by its URL format and preserves its saved credential. The
  desktop binary no longer embeds the old default host address. (#101)
- **Microsoft Store listing automation.** The publisher prepares a draft,
  copies the localized What's new text and listing images from this repo,
  and reads back the listing before submitting it. The 0.4.4 Store status
  and publication procedure are recorded in the release docs. (#83, #100)
- **Research.** The usability study materials are ready for recruitment.
  The encrypted pairing transport decision is documented for future
  implementation. (#105, #107)

Existing agents and tokens remain compatible. No agent upgrade is needed
for the changes in this release.
