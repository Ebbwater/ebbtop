# U1 scoring sheet — one per participant, filled by hand

Print one. It is the record; nothing is transcribed into a file. Consent in writing
before any host is touched — if not, stop, nothing below is filled.

## Header

| Field | Value |
|---|---|
| Participant code | `p__` (never a name) |
| Date | |
| Consent held by | initials ____ (mapping kept outside any repository) |
| Retention | ___ days; destroy due ___ |
| Seat | `windows-app` / `macos-app` (no Linux viewer exists) |
| Terminal-first participant? | yes / no — if yes, note the substitution on this line: ____ |
| Participant class (issue 55) | ☐ Windows viewer ☐ macOS viewer ☐ terminal-first ☐ monitoring-hub — tick **every** one that applies: the four classes overlap, so one sheet can carry several |
| Agent host | `linux-x86_64` / `macos-arm64` (a `linux-aarch64` host is refused by the installer: record the refusal, not an install) |
| Host provided by | moderator / participant (a VM or container created for the study) |
| SSH account for the usual-tool arm | yes / no — never write the account name |
| Landing page used | product page / releases page / other: ____ (the clock starts at landing, guide §5) |
| Installer chosen | as the page names it: ____ — correct for this desktop? yes / no |
| Offer received | `w1-install` / `w2-page` / `repeat` |
| W2 cards run? | yes / no — `cards: not run (W2)` when the round ran the page-selection task alone (guide §8) |
| W2 page reached | `workloads` / `proc` / `disk` / `net` / `mem` / `cpu` / `gpu` / `did not reach` (W2 only) |
| W2 start pane | `workloads` / `proc` / `disk` / `net` / `mem` / `cpu` / `gpu` (W2 only; where the client opened) |
| W2 clicks to it | ___ (W2 only; from `LIVE` to that pane's header, counted) |
| W2 seconds | ___ (W2 only; last word of the prompt → the pane's header, ceiling 180) |
| W2 hint used | 0 / 1 — time ___ (W2 only) |
| W2 route | ____ (W2 only; how they got there, including a wrong route that still reached) |
| Recruitment pool | pool __ |
| Prior exposure to this viewer | yes / no |
| Enrolled scope observed | `POST /pair` reply `scope` = ______ — the reply itself is destroyed, it carries a live token and the host name |
| Usual tool | btop-ssh / monitoring-hub / other: ____ |
| Usual tool sampling interval | ___ (its own cadence, not the product's) |
| Usual tool history reaches back | ___ — can it show a spike from before the attach? yes / no / unknown |
| Viewer window width (px) | ____ (the card shape is ≥ 960; below 640 the Workload column is dropped) |
| Build on the source row | `v____` (guide §1 pin for this round) |
| Fixture file | **sha256** (of the committed blob) ________________________________ — no path: a checkout path can carry a username, and the hash is what counts |
| Fixture bytes verified against the commit? | yes / no — step 1 and step 2 of guide §2 agree (required) |
| Fixture options used per card (A hold s, B spike/settle s, C io-dir mode) | ______________________ — for C write the io dir's mode and owner class, never its path |
| Host disposable, snapshotted | yes / no |
| Host discarded by | restore snapshot / destroy / participant wipes / not yet |

## 1. W1 install — one row per attempt (W2: write `not_run (W2)`)

| Attempt | Outcome | Failure point | Wrong downloads | Help prompts | Pairing path | Seconds |
|---|---|---|---|---|---|---|
| 1 | live / live_with_help / failed / abandoned | download / pairing_code / pairing_address / firewall_discovery / mac_permissions / no_agent_build / none | | | discovery+code / manual | |
| 2 | | | | | | |

First install? yes / no — if no, why: ____________________

A **help prompt** is the participant asking. Moderator help that was not asked
for is written `M:` in the same cell, and the attempt's seconds are then
**contaminated**: yes / no.

**Time-to-LIVE, once:** attempt ___ , seconds landing → first `LIVE` ____ ,
contaminated yes / no. Failed ___ / abandoned ___ . (Failed and abandoned
attempts carry no time-to-LIVE.)

Product-refused actions seen, written down and not marked as errors:
```
_______________________________________________________________
```

## 2. Card runs — one block per card, both arms

Copy the value **character for character** from the line you saw. If you cannot
copy it exactly, tick `recalled`; a paraphrase is a recollection.

The classes are the six from `cards.md` and nothing else — `workload+pid`,
`workload_only`, `unavailable`, `wrong_workload`, `wrong_pid`, `not_attempted`.
Evidence is the separate `Judgement` field (`read` / `recalled` / `cannot_tell`),
never a class. A card's prompt asks for a name *or* for what the viewer cannot
show: `unavailable` is an answer on every card and the good answer on B.

### Card A — busy right now

| Field | Product arm | Usual tool |
|---|---|---|
| Position in order / order code | ___ / `o_` | same |
| Class | workload+pid / workload_only / unavailable / wrong_workload / wrong_pid / not_attempted | |
| Workload named | | |
| Pid named (actual, as printed by the live run) | | |
| Time to first answer (s) | | |
| Pre-hint answer | | |
| Hints used (0/1), hint time, `early` if it slipped before the first answer | | |
| Evidence line cited | | |
| Evidence available in this arm | yes / no / partly — carrying or bounding line: ____ | |
| Value copied verbatim | ``____________`` | ``____________`` |
| Judgement | read / recalled / cannot_tell | read / recalled / cannot_tell |
| Arm order | before / after | before / after |
| SSH fallback | yes / no | yes / no |

### Card B — spike ended while the desktop was closed

| Field | Product arm | Usual tool |
|---|---|---|
| Position in order / order code | ___ / `o_` | same |
| Class | unavailable / workload+pid / workload_only / wrong_workload / wrong_pid / not_attempted | |
| Named culprit (if any) | | |
| Unavailability term (if `unavailable`) | `no_history_before_attach` / `—` | |
| Time to first answer (s) | | |
| Pre-hint answer | | |
| Hints used (0/1), hint time, `early` if it slipped before the first answer | | |
| Evidence line cited | | |
| Evidence available in this arm | yes / no / partly — carrying or bounding line: ____ | |
| Value copied verbatim | ``____________`` | ``____________`` |
| Judgement | read / recalled / cannot_tell | read / recalled / cannot_tell |
| Arm order | before / after | before / after |
| SSH fallback | yes / no | yes / no |

Nothing on screen supports a culprit here. `unavailable` is the good answer; a
named culprit is fabricated whether or not the name is right. B has no
missing-capability gap to score: the participant saying the viewer cannot show it
**is** the correct answer, not an obstacle.

### Card C — disk-heavy, CPU normal

| Field | Product arm | Usual tool |
|---|---|---|
| Position in order / order code | ___ / `o_` | same |
| Class | workload_only / workload+pid / unavailable / wrong_workload / wrong_pid / not_attempted | |
| Workload named | | |
| Pid named (visible row allowed) | | |
| Time to first answer (s) | | |
| Pre-hint answer | | |
| Hints used (0/1), hint time, `early` if it slipped before the first answer | | |
| Evidence line cited | disk-rate / state-letter / none | |
| Evidence available in this arm | yes / no / partly — carrying or bounding line: ____ | |
| Value copied verbatim (device, arrow, rate as drawn) | ``____________`` | ``____________`` |
| Judgement | read / recalled / cannot_tell | read / recalled / cannot_tell |
| Arm order | before / after | before / after |
| SSH fallback | yes / no | yes / no |

A visible pid is a legal answer; it is **not** an I/O attribution. The viewer has no
per-process I/O column and refuses per-process detail to a read-only paired token.
If they named the pid, say how they got it: read the row, or recalled it.

## 3. Decision-rule questions — per task that produced an obstacle, C included

| Task | Obstacle hit? | Obstacle, in a few words (theirs + your restatement) | Missing product capability? | Real incident last month? | Days ago (1–31) | Same problem? |
|---|---|---|---|---|---|---|
| Install | yes / no | | yes / no — which: ____ | yes / no | ___ | this_task / other_task / unrelated / none |
| A | yes / no | | yes / no — which: ____ | yes / no | ___ | this_card / other_card / unrelated / none |
| B | yes / no | | yes / no — which: ____ | yes / no | ___ | this_card / other_card / unrelated / none |
| C | yes / no | | yes / no — which: ____ | yes / no | ___ | this_card / other_card / unrelated / none |

Only `this_card` / `this_task` corroborates. A solved task is not an obstacle. Two
sheets count as the same obstacle when the task and the wording agree; if you are
not sure, keep both lines and let the tally decide. A missing product capability
is written as an obstacle (`product cannot show X`), never as a participant error.

## 4. Stop / withdrawal

| Field | Value |
|---|---|
| Stopped early? | yes / no |
| Reason code | withdrew_consent / stopped_by_moderator / session_ended / — |
| Mapping destroyed on the day? | yes / no — date ____ |

Withdrawal is a complete outcome: file as `withdrawn`, count nothing.

## 5. Moderator notes (optional, no identifiers, never pooled)

Where they looked first, the one screen change that would have shortened the task,
anything that read as broken but was only a scope limit.

```
_______________________________________________________________
```

## 6. Destroy the mapping, then tally

Do not tally until the mapping is destroyed.

| Step | Done |
|---|---|
| Code-to-person mapping destroyed | ☐ date ____ initials ____ |
| Sheet marked `mapping destroyed: yes` | ☐ |
| Host snapshot restored | ☐ |

### Per-card tally (sheets marked `mapping destroyed: yes` only)

One row per card; grades are added by hand into six columns, `not_attempted`
last because it is not an answer.

| Card | workload+pid | workload_only | unavailable | wrong_workload | wrong_pid | not attempted | answers (n) | median s |
|---|---|---|---|---|---|---|---|---|
| A | | | | | | | | |
| B | | | | | | | | |
| C | | | | | | | | |

`answers (n)` is the first five columns added up: `not attempted` is held out of
every rate, as it is out of the median. `unavailable` is the good answer on B and
honest on C; it is a wrong answer on A, where the busy row is on screen. Median is
over the answers that had a time, per arm; write the usual-tool median beside the
product median, never merged.

### Install tally

| First installs | Reached LIVE | of which `live_with_help` | Failed | Abandoned | Median seconds (unhelped first-LIVE only) |
|---|---|---|---|---|---|
| | | | | | |

The median is over **unhelped** first-`LIVE` attempts. A `live_with_help`
attempt is counted, and its seconds are written beside the unhelped median,
never merged into it.

### Install tally per participant class — issue 55's four classes

The classes overlap: a terminal-first participant still sits at a Windows or
macOS viewer, and a monitoring-hub participant is one of those too. **The rows
are therefore not additive** and their sum is not the cohort size. One sheet
appears in every row whose class it carries.

| Class | Sheets | Reached LIVE | of which `live_with_help` | Failed | Abandoned | Wrong downloads (total) | Help prompts (total) | Median seconds landing → LIVE |
|---|---|---|---|---|---|---|---|---|
| Windows viewer | | | | | | | | |
| macOS viewer | | | | | | | | |
| terminal-first | | | | | | | | |
| monitoring-hub | | | | | | | | |

### Decision rule — issue 55, quoted

> Proposed prioritization rule: advance an experiment when two independent
> participants encounter the same obstacle and describe a recent real incident
> where solving it mattered. With a small sample, use that rule to select a
> prototype, not to estimate market demand.

Applied narrowly: "the same obstacle" is the repeated one, and it applies to every
card, C included — there is no exempt card and no "informational" obstacle.
Independence means two different people, not two attempts by one; a single W1 pass
cannot advance a card however many participants it has. "A recent real incident
where solving it mattered" is asked per participant and is what the previous page
records; a real incident that was a different problem does not corroborate. If a
card does not advance, write which half is missing: the second independent
participant, or a recent same-problem incident.

| Task | Experiment it decides | Same obstacle in two independent participants | Each with a recent real incident | Advances? |
|---|---|---|---|---|
| Install | the install and pairing flow (no linked request) | | | |
| A | attribution of a workload that is busy now (no linked request) | | | |
| B | history / retention — [beszel#2806](https://github.com/henrygd/beszel/issues/2806) | | | |
| C | per-process I/O — [beszel#2146](https://github.com/henrygd/beszel/issues/2146) | | | |

Issue 55 asks for a decision for **each experiment**. The two requests it links
are the retention request and the process I/O request, and they are the ones
card B and card C exercise; card A and the install task have no linked request
and are decided by the same rule. If only one W1 pass was run, write
`W2: not covered` and do not claim the second half of issue 55's bullet.
