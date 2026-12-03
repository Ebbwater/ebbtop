# EbbTop 0.4.0

Themes, sortable workloads, a Settings shortcut and quieter read-only
pairing.

- **Themes.** Settings has a new Theme tab with Dark (the default, colours
  unchanged), Light and High contrast. Your choice applies at once and is saved
  in `config.json`. You can also add your own themes as JSON files in the
  themes folder next to `config.json`. A broken theme file is refused with a
  one-line error and the app keeps the theme it had. The contrast numbers for
  each built-in theme are in `docs/accessibility-audit.md`. User themes are not
  contrast-checked. (#40)
- **Sortable Workloads.** Click any Workloads column (Workload, PIDs, CPU%,
  MEM%, Mem) to sort by it, and click again to reverse. The process table's
  Workload column now sorts too. A fresh launch keeps the old order, biggest
  memory first. (#42)
- **Fix: clicking a process table header now sorts it.** Before, only the
  keyboard could change the sort. A mouse click on a header did nothing.
- **Ctrl+, / Cmd+, opens Settings.** It works while a text field has focus and
  does not type the comma. The Settings button's hover text shows the shortcut.
  (#41)
- **Read-only pairing is quieter.** An agent now journals one read-only refusal
  per kind of request per connection, instead of one a second. A client paired
  with a read-only code no longer asks for process detail. The detail pane says
  why it is empty, and Kill is disabled with the same reason. (#29)
- **Agent version.** An agent version the client cannot read (`dev`, `1.2.x`)
  shows as unknown. It no longer raises the upgrade notice. The active Sources
  row shows the agent version. (#17)

Agents: the read-only journal change is agent-side. To get it, upgrade an
existing agent with
`curl -fsSL https://github.com/Ebbwater/ebbtop/releases/latest/download/ebbtop-install.sh | bash -s -- --update`.
Older agents keep working with 0.4.0 clients, with the same tokens. There is no
wire-format change and no new privilege.
