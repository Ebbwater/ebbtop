# Step 7 overnight check — owner runbook

Acceptance brief step 7 (`plan.md:50`): overnight, next morning check
`%LOCALAPPDATA%\ebbtop\ebbtop.log`; each minute line has `gaps=`,
`reconnects=`, `interval_p95=`; a `disconnected` line during sleep followed
by recovery is expected. Steps 1–6 already passed 2026-11-09
(`plan.md:63-68`); only step 7 is unrecorded (`plan.md:69`).

## Short answer: no dedicated fresh overnight run is needed

If the desktop has been running EbbTop for a long time, **the existing log
usually suffices — run the helper now and judge by the span it prints**
(see “Does the existing log suffice?” below). A fresh overnight is only
needed when the printed span does not actually cover an overnight/sleep
period (for example because the log rotated at 2 MiB, or the client was
restarted recently). In that case the remedy is simply to leave the
already-running client alone until the next morning and re-run — there is
no special setup, no test harness, and nothing to launch or configure.

The helper is a read-only local parser: it reads one local log file,
prints no token (it reads neither the credential store nor any token
file), opens no port, and does no network I/O
(`deploy/acceptance-desktop.ps1:1,12-15`; `deploy/parse-ebbtop-log.sh:13-16`).
It can be run at any time, including while EbbTop is running.

## How the log is produced (why the span is the evidence)

- While a client session runs, a logger task appends one summary line
  every 60 seconds (`crates/ebbtop-gui/src/app.rs:957-968`).
- Each summary line carries `conn=`, `interval_p50/p95/max`, `lag_*`,
  `proc_interval_p95`, `gaps=`, `repeats=`, `reconnects=`, `samples=`
  (`crates/ebbtop-core/src/history.rs:500-522`).
- Disconnect events are also logged as they happen
  (`crates/ebbtop-gui/src/app.rs:985-989`), and each client start logs a
  `start url=` line (`:977`).
- Rotation: when `ebbtop.log` exceeds 2 MiB (`LOG_MAX = 2 * 1024 * 1024`,
  `crates/ebbtop-gui/src/store.rs:636`), the next append first renames it
  to `ebbtop.log.1` and starts a fresh file (`:664-683`). Timestamps are
  local time with offset (`%Y-%m-%dT%H:%M:%S%z`, `:684`), so the printed
  span is directly readable.
- Both parsers print the span as the first..last line timestamps of the
  file they read (`deploy/acceptance-desktop.ps1:30-32`;
  `deploy/parse-ebbtop-log.sh:47-48,81`) and the summary-line count
  (`deploy/acceptance-desktop.ps1:27-29`;
  `deploy/parse-ebbtop-log.sh:50`).

## Does the existing log suffice? — judge by the printed span

Run the helper (below) and apply these criteria to section (a) output:

**Suffices (record step 7 from the existing log) when all hold:**

1. Summary lines present (`summary:` count ≥ 1; the scripts refuse to
   verdict otherwise — `deploy/acceptance-desktop.ps1:59-61`,
   `deploy/parse-ebbtop-log.sh:42-45`).
2. The printed span starts before an overnight/unattended period and ends
   after it — i.e. it crosses the night (evening → next morning), not
   merely the last few hours. If the desktop slept, a `disconnected`
   line during sleep followed by recovery is expected and is not a
   failure (`plan.md:50,69`; `deploy/acceptance-desktop.ps1:56`). If the
   desktop never sleeps, a span crossing the night hours while LIVE
   counts as the overnight run.
3. `VERDICT: PASS` (all `interval_p95 < 2000 ms`, no unexplained
   gap/disconnect combination — `deploy/acceptance-desktop.ps1:49-57`).

**Not yet (leave it running; re-run next morning) when:**

- The span covers only recent hours. Usual causes: the 2 MiB rotation
  renamed the earlier file to `ebbtop.log.1` (`store.rs:636,678-683`), so
  the current `ebbtop.log` starts at the rotation point; or the client
  was (re)started recently (look for `start url=` lines —
  `deploy/parse-ebbtop-log.sh` prints a `start:` count at `:52,80`).
  A `PASS` over a short span proves only that span. Honest options:
  (a) simply wait one more night — the client is already running, so
  this costs nothing; or (b) if the coordinator accepts it, parse the
  rotated `ebbtop.log.1` separately (sanctioned copied-log path below)
  and record both spans/verdicts explicitly. Do not present a
  short-span PASS as an overnight PASS.
- No summary lines yet: let the client run a minute and re-run
  (`deploy/acceptance-desktop.ps1:60`).

Note on counters: `gaps=`/`reconnects=` in a summary line are cumulative
within the session that wrote it (`history.rs:518-520`), and the parsers
report first/last/delta over the file (`deploy/acceptance-desktop.ps1:46-47`;
`deploy/parse-ebbtop-log.sh:83-84`). A client restart inside the file
starts a new session (new `start url=` line, `app.rs:977`); if you see
multiple starts, record the span honestly rather than reading the delta
as one uninterrupted session.

## Owner checklist (copy-paste)

```text
EVENING (only if EbbTop is not already running):
[ ] Launch EbbTop from the desktop shortcut and confirm LIVE.
[ ] Leave it running. Nothing else to do — no logging switch, no setup.

ANYTIME / NEXT MORNING on the desktop (PowerShell, repo root):
[ ] powershell -ExecutionPolicy Bypass -File deploy\acceptance-desktop.ps1
    (add  -LogPath <path>  only if the log is not the default
     %LOCALAPPDATA%\ebbtop\ebbtop.log)
[ ] Read section (a) only: lines / span / interval_p95_ms max /
    gaps (cumulative) / reconnects (cumulative) / last summary / VERDICT.
[ ] Judge the span (see criteria above): does it cross an overnight period?
[ ] Send the coordinator section (a) text exactly as printed, plus the date.
    The script never prints a token, so section (a) is safe to paste as-is.
    Sections (b)/(c) are the already-passed step 4 / checklist re-runs —
    you can ignore them for step 7.
```

## Alternative sanctioned path: copied log + `parse-ebbtop-log.sh`

`plan.md:69` sanctions parsing a copied log on Linux/macOS instead of
running the desktop helper:

```sh
deploy/parse-ebbtop-log.sh <logfile>       # or LOGFILE=... deploy/parse-ebbtop-log.sh
```

Defaults if no path is given: macOS `~/Library/Application Support/ebbtop/ebbtop.log`,
Linux `~/.local/share/ebbtop/ebbtop.log` (`deploy/parse-ebbtop-log.sh:8-10,24-29`).
Exit codes: 0 = PASS, 1 = REVIEW (or no summary lines), 2 = log not found
(`deploy/parse-ebbtop-log.sh:18-20,30,42-45,88-102`). The same path works
for a rotated `ebbtop.log.1` copied off the desktop — verdicts are per
file, so record each file's span separately.

### Verdict-logic differences (why REVIEW means “look by hand”, not “fail”)

The two parsers print the same maxima fields but reach REVIEW by slightly
different predicates — on a REVIEW from either, hand-inspect the log
around the `disconnected` lines; do not record a pass:

| Check | `acceptance-desktop.ps1` | `parse-ebbtop-log.sh` |
|---|---|---|
| Any `interval_p95 >= 2000` | REVIEW (`:49-50`) | REVIEW, exit 1 (`:88-91`) |
| Disconnects without gap increases | REVIEW (`:51-52`) | — (instead: no `conn=connected` summary after last disconnect → REVIEW, `:66-75,92-95`) |
| Gap increases with no disconnect to explain them | REVIEW (`:53-54`) | REVIEW only if zero disconnected lines in file (`:96-101`) |
| Extra output | — | `recovery after last disconnect: yes/no`, `start:` count (`:80,85`) |

## Recording the result in `plan.md` (coordinator edits — 3 places)

> Owner: paste section (a) to the coordinator; these edits are the
> coordinator’s. Templates below use `<placeholders>` for the actual
> script output. Note the stale paragraph at `plan.md:54-59` (“Only step 3
> is evidenced… Steps 1, 2, 4, 5, 6, 7 are not yet recorded”) contradicts
> the table at `plan.md:63-68` and the summary at `plan.md:40` — Edit 2
> replaces it.

**Edit 1 — Evidence-table row** (insert after `plan.md:38`, model: dated
rows at `plan.md:34-38`):

```markdown
| EbbTop acceptance step 7 (overnight log) | `VERDICT: PASS` — span <first> .. <last>; `interval_p95_ms: max=<N> last=<N> lines_ge_2000=0`; gaps (cumulative) delta=<N> (lines_with_increase=<N>); reconnects (cumulative) delta=<N>; <N> `disconnected` line(s), each followed by recovery (expected during sleep per step 7) | `powershell -ExecutionPolicy Bypass -File deploy\acceptance-desktop.ps1`, <YYYY-MM-DD> |
```

**Edit 2 — replace the stale paragraph** (`plan.md:54-59`) **and** fix the
summary sentence (`plan.md:40`, change “…is still pending.” to
“Step 7 (overnight log) pass (<YYYY-MM-DD>).”):

```markdown
Done on the Windows desktop: steps 1–7 pass (steps 1–6: reboot launch, stacked layout, LIVE in 1 s, p95 1138 ms, btop match, no-SSH LIVE, reboot reconnect with no token prompt, 2026-11-09; step 7: overnight log, see Evidence). Run
`powershell -ExecutionPolicy Bypass -File deploy\acceptance-desktop.ps1` on the
desktop: it prints the step 7 log summary, the step 4 btop snippet, and this
checklist. Tailnet-only: it reads the local log, never prints the token, and
opens nothing.
```

**Edit 3 — Remaining-acceptance row** (replace `plan.md:69`):

```markdown
| 7. Overnight log check | Pass: `VERDICT: PASS`, interval_p95 max <N> ms (< 2000), gaps delta <N>, reconnects delta <N>, span <first> .. <last> (<YYYY-MM-DD>) | Next morning run the helper above (or `deploy/parse-ebbtop-log.sh <log>` on a copied log). Paste the VERDICT plus `gaps`/`reconnects`/`interval_p95` maxima. A `disconnected` line during sleep with recovery is expected |
```

## REVIEW handling

- `VERDICT: REVIEW` is **not** a pass and must not be recorded as one.
- First read the REVIEW reason printed by the script
  (`deploy/acceptance-desktop.ps1:50-54`): some `interval_p95 >= 2000`
  (brief pass bar is < 2000), disconnects without gap increases, or gaps
  increased with no disconnected line explaining them.
- Hand-inspect `ebbtop.log` around the `disconnected` lines and the
  surrounding summary lines (`last summary:` is the final one), or copy
  the log and run `deploy/parse-ebbtop-log.sh <log>` for its
  recovery-after-disconnect check (`deploy/parse-ebbtop-log.sh:66-75,85,92-95`).
- Remember the two parsers’ predicates differ (table above): a REVIEW
  from one and PASS from the other is possible; report both outputs
  verbatim to the coordinator rather than choosing the favourable one.
