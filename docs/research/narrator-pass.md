# Narrator qualification pass — script (issue 92)

Status: ready to run, not run. No Windows host is currently available
to the project fleet, so this pass is written for whoever sits at a
Windows machine (owner or volunteer) with the steps, expected
announcements, and recording sheet in one place. File one defect per
mismatch on #71/#72/#74 with the exact spoken text quoted.

## Prerequisites

- Windows 10 (1809+) or Windows 11, x64. Narrator: `Win+Ctrl+Enter`.
- EbbTop from the current release (Microsoft Store MSIX or the GitHub
  Windows ZIP — say which on the sheet; the Store build and the ZIP
  build differ only in update delivery).
- A disposable Linux agent host reachable from the Windows machine
  (same LAN, tailnet or VPN — the pairing flow itself must be the
  shipped one; this pass also covers it):
  `ebbtop-agent --pair` prints a six-digit code.
- A workload to find: run a known busy process on the agent host
  (e.g. `while :; do :; done` in a shell) so row and meter
  announcements have something to read.

## Task script

Tick each row on the recording sheet as you go. Quote what Narrator
actually says; "about right" is a `recalled` judgement, not a pass.

1. **Launch and first paint.** Open EbbTop. Expected: window title
   announced; the connection badge ("LIVE" once connected) reachable
   by Tab near the start of the tab order.
2. **Dashboard numbers.** Tab through the pane titles and meters.
   Expected per pane: title with its model where present, then the
   meter readings as text (per-core CPU `C0`..`C11` with percentages,
   memory Used/Swap totals, disk used/total, network rates). A pane
   that reads as silence or a bare "group" is a failure — record the
   exact words.
3. **Process rows.** Tab into the process table. Expected: each row
   announces as a row with its process name, pid and CPU/MEM figures;
   arrow/Tab movement lands on rows in order; pressing Space on a
   busy row selects it and the detail pane appears with its facts.
4. **Workload rows and filter.** Tab to a workload row, press Space.
   Expected: the process table filters to that workload and announces
   the change through its row names/count.
5. **Headers.** Tab to the sort headers. Expected: each header is a
   named, activatable control (announces its column name; Space sorts
   and the direction glyph or state is conveyed).
6. **Kill dialog.** Select a disposable dummy process (a `sleep`),
   Tab to Kill, activate. Expected: dialog takes focus immediately,
   its title and consequence text are read, TERM is the default
   focused control, Escape closes and returns focus to the table.
   Confirm the kill, then listen for the outcome announcement.
7. **Settings traversal.** Open Settings (`Ctrl+,` or the button).
   Expected: tabs are reachable and named, fields announce their
   labels, and closing returns focus to the dashboard where it was.
8. **Connection loss announcement.** Pause/stop the agent (or block
   its port on the host firewall). Expected: within a few seconds the
   badge change is announced without pressing any key. Restart the
   agent and listen for the recovery announcement.
9. **Language switch.** In Settings → Display, switch the UI language
   to Simplified Chinese. Expected: interface text changes; rows,
   meters and alerts read in Chinese (voice switch where the
   synthesizer supports it) — record what the voice actually did,
   especially for rows and meter values.

## Recording sheet

| # | Task | Expected announcement (short form) | Heard (quote it) | Match? |
|---|---|---|---|---|
| 1 | Launch, badge | window title, then LIVE reachable by Tab | | |
| 2 | Dashboard meters | per-pane titles + meter readings as text | | |
| 3 | Process rows | row role + name/pid/CPU/MEM per row; Space selects | | |
| 4 | Workload filter | row activation filters the table | | |
| 5 | Sort headers | named activatable headers | | |
| 6 | Kill dialog | focus in dialog, consequence read, TERM default, outcome announced | | |
| 7 | Settings | named tabs/fields, focus returns on close | | |
| 8 | Disconnect/reconnect | STALE then LIVE announced unprompted | | |
| 9 | Language switch | Chinese text read in a Chinese voice (rows/meters at minimum) | | |

Header for the sheet: date, Windows version, build source (Store MSIX
version as shown in the app / GitHub ZIP tag), agent host shape (Linux
x86_64), your usual screen reader experience (first time / regular
Narrator user / regular JAWS/NVDA user — Narrator-specific wording
differences are expected and worth noting).

## Filing results

- One defect per mismatch on #71 (gauges), #72 (rows) or #74 (other),
  quoting the exact spoken output and the task number above.
- A clean pass is recorded per task, not globally: write `pass` in
  the Match column with the quote that convinced you.
- Update #92 with the completed sheet; the audit's passing inventory
  keeps headless AccessKit evidence and this pass as separate rows.
