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
| Agent host | `linux-x86_64` / `macos-arm64` (a `linux-aarch64` host is refused by the installer: record the refusal, not an install) |
| Offer received | `w1-install` / `w2-page` / `repeat` (W2 = page selection only) |
| W2 page reached | `workloads` / `proc` / `disk` / `net` / `mem` / `cpu` / `gpu` / `did not reach` (W2 only) |
| W2 start pane | `workloads` / `proc` / `disk` / `net` / `mem` / `cpu` / `gpu` (W2 only; where the client opened) |
| W2 clicks to it | ___ (W2 only; from `LIVE` to that pane's header, counted) |
| Recruitment pool | pool __ |
| Prior exposure to this viewer | yes / no |
| Enrolled scope observed | `POST /pair` reply `scope` = ______ |
| Usual tool | btop-ssh / monitoring-hub / other: ____ |
| Viewer window width (px) | ____ (the card shape is ≥ 960; below 640 the Workload column is dropped) |
| Build on the source row | `v____` (guide §1 pin for this round) |
| Fixture file | path __________________ **sha256** (of the committed blob) ________________________________ |
| Fixture bytes verified against the commit? | yes / no — step 1 and step 2 of guide §2 agree (required) |
| Fixture options used per card (A hold s, B spike/settle s, C io-dir) | ______________________ |
| Host disposable, snapshotted | yes / no |

## 1. W1 install — one row per attempt (W2: write `not_run (W2)`)

| Attempt | Outcome | Failure point | Wrong downloads | Help prompts | Pairing path | Seconds |
|---|---|---|---|---|---|---|
| 1 | live / live_with_help / failed / abandoned | download / pairing_code / pairing_address / firewall_discovery / mac_permissions / no_agent_build / none | | | discovery+code / manual | |
| 2 | | | | | | |

First install? yes / no — if no, why: ____________________

**Time-to-LIVE, once:** attempt ___ , seconds page-open → first `LIVE` ____ .
Failed ___ / abandoned ___ . (Failed and abandoned attempts carry no time-to-LIVE.)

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
| Hints used (0/1), hint time | | |
| Evidence line cited | | |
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
| Hints used (0/1), hint time | | |
| Evidence line cited | | |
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
| Hints used (0/1), hint time | | |
| Evidence line cited | disk-rate / state-letter / none | |
| Value copied verbatim (device, arrow, rate as drawn) | ``____________`` | ``____________`` |
| Judgement | read / recalled / cannot_tell | read / recalled / cannot_tell |
| Arm order | before / after | before / after |
| SSH fallback | yes / no | yes / no |

A visible pid is a legal answer; it is **not** an I/O attribution. The viewer has no
per-process I/O column and refuses per-process detail to a read-only paired token.
If they named the pid, say how they got it: read the row, or recalled it.

## 3. Decision-rule questions — per card that produced an obstacle, C included

| Card | Obstacle hit? | Real incident last month? | Days ago (1–31) | Same problem? |
|---|---|---|---|---|
| A | yes / no | yes / no | ___ | this_card / other_card / unrelated / none |
| B | yes / no | yes / no | ___ | this_card / other_card / unrelated / none |
| C | yes / no | yes / no | ___ | this_card / other_card / unrelated / none |

Only `this_card` corroborates. A solved card is not an obstacle.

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

| First installs | Reached LIVE | Failed | Abandoned | Median seconds (first-LIVE only) |
|---|---|---|---|---|
| | | | | |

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

| Card | Same obstacle in two independent participants | Each with a recent real incident | Advances? |
|---|---|---|---|
| A | | | |
| B | | | |
| C | | | |

If only one W1 pass was run, write `W2: not covered` and do not claim the second
half of issue 55's bullet.
