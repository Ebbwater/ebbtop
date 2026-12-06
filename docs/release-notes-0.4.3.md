# EbbTop 0.4.3

Dialogs take the keyboard, and the Store submission path is repaired.

- **Both dialogs take focus when they open.** The kill confirmation and Settings
  used to leave the keyboard where it was, behind them in the tab order: the
  confirm's first button was 84 Tab presses away and Settings' first control
  was 10. Each now focuses its own default control on the frame it opens, and
  only on that frame, so Tab still moves on normally. (#70)
- **The selection colour was fixed in 0.4.2's audit; this release records the
  remainder.** The audit now names the two accessibility gaps it does not fix:
  the process table's rows are not announced individually, and the painted
  resource gauges (per-core CPU, memory and disk totals, GPU and network
  values) are not exposed to screen readers. Both have a retained test.
- **Every pointer target records its size.** The audit measures the app's
  interactive minimum at 20 px for buttons, drop-downs and text fields and
  22 px for a table row, against the 24 px WCAG 2.2 asks for. The Store
  accessibility statement states that limit rather than claiming the criterion.
  (#70)
- **The Store publishing wrapper is repaired.** The automatic submission, which
  first ran for 0.4.2 and failed before reaching Microsoft, now starts the
  Windows `msstore.cmd` through `cmd.exe` instead of handing a batch file to
  CreateProcess, keeps the CLI's own failure reason with credentials redacted,
  and runs its 65-test suite before any Partner Center call. (#76, #79)

Agents: nothing changed on the agent side, so no upgrade is needed. Older agents
keep working with 0.4.3 clients, with the same tokens. There is no wire change in
this release.

Store note: this is the first submission to carry the accessibility statement.
The pointer-target limitation above is stated in that field, not glossed over.
