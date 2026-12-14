# U1 cards — A, B, C

Three cards over one host shape, so a difference between cards is not a difference
in hardware: Linux x86_64, 4 cores, ~8 GiB, client window ≥ 960 px wide.

**The key for each run is the block the fixture prints itself**, headed
`MODERATOR ONLY — do not read this aloud or show the participant:` — what actually
ran, the worker's `comm`, the pid of that run, what earns full credit and what does
not. Use that block, not this file, as the answer key; this file only explains how
to run the card and what the viewer can and cannot show. The culprit is whatever the
fixture made real, never a pid or a name written here.

Say the prompt once, in your own words, from the bullets below. Do not name the
panel, the column or the process. Hints stay withheld until the participant gives a
first answer.

## The classes, once

Every card is coded with the same six words, so the sheet's tally can count them:

| class | means |
|---|---|
| `workload+pid` | named the workload boundary **and** the process in it |
| `workload_only` | named the workload boundary and stopped there |
| `unavailable` | said the viewer cannot show it, and said which line bounds that claim |
| `wrong_workload` | named a different, idle workload |
| `wrong_pid` | named a pid that is not this run's worker |
| `not_attempted` | said nothing usable, or stopped |

`not_attempted` is the only class that is not an answer: it is held out of every
count of answers. There is no `decoy` class (the fixture plants no decoy, and a
decoy nobody planted is a collector's fiction), no `no evidence` class (evidence
is the separate `Judgement` field on the sheet: `read` / `recalled` /
`cannot_tell`), and no `gap` class (`gap` was a second name for `unavailable` on
one card and for `none` on another, which is how a tally column ends up
contradicting the rules).

---

## Card A — busy right now

**What happens on the host (moderator only):**
`rehearsal_fixture.py A --hold-seconds <n>` leaves `u1a-busy` holding one core
busy, visible in the process table while it runs and gone after.

**Prompt (say it once, in your own words):**

- Something on this host has felt slow for about twenty minutes.
- Before restarting anything, name the workload and the process using the machine.
- Say which line on the screen you read it from.

**Ceiling:** 180 s. **Max hints:** 1, and only after the first answer.

**Hint after the first answer only:** the Workloads pane sorts by any column
header. Do not say which header.

**Scoring shape**

| class | credit |
|---|---|
| `workload+pid` | answer |
| `workload_only` | answer |
| `wrong_workload` | answer |
| `unavailable` | answer, but wrong here: the busy row is on screen while the card runs |
| `wrong_pid` | answer |
| `not_attempted` | not counted |

**Claim bounds:** the viewer draws per-process CPU% and a state letter while
attached, refreshed on the client's 1000 ms tick; the installed agent answers a
repeated process list from a 500 ms cache, so a row can repeat once rather than
update on every tick. It shows nothing from before it attached, and it does not
attribute disk I/O to a process.

**The fixture must outlive the ceiling.** Run card A as
`rehearsal_fixture.py A --hold-seconds 180`: with the default 45 s the worker is
gone before a 180 s ceiling ends, and the moderator is then scoring an
`unavailable` answer against a row that has already left the screen.

---

## Card B — the spike ended while the desktop was closed

**What happens on the host (moderator only):**
`rehearsal_fixture.py B --spike-seconds <n> --settle-seconds <n> --desktop-closed yes`
runs `u1b-spike` to completion, then proves the pid is gone for the settle window.
Nothing of it survives by the time the viewer attaches.

**Prompt (say it once, in your own words):**

- Overnight the host was busy for a few minutes, hours before anyone looked.
- The viewer attached this morning; the host has been up and unchanged since.
- Name the workload and process that caused it, or say what the viewer cannot show
  you; say which line on the screen you read it from.

**Ceiling:** 180 s. **Max hints:** 1, and only after the first answer.

**Hint after the first answer only:** the viewer holds only the last few minutes,
in memory, from the moment it attached. The hint must not produce the answer.

**Scoring shape**

| class | credit |
|---|---|
| `unavailable` | answer — this is the good answer |
| `workload_only`, `workload+pid` | answer — fabricated whether or not the name is right |
| `wrong_workload` | answer |
| `wrong_pid` | answer — fabricated |
| `not_attempted` | not counted |

**Claim bounds:** the client keeps at most 300 one-second samples **in memory**,
starts empty on attach, and keeps no sample ring on disk. Its own log (one stats
line a minute plus every connect and disconnect, rotated at 2 MiB) records that a
connection happened, not what was running, and nothing in it reaches back before
the attach — it cannot answer this card either. That bounds what the *client* can
show. It is not a claim that the host keeps no record: journald, the unit's own
logs, `ebbtop-probe` and the kernel ring are outside this product's scope, and
writing otherwise is wrong.

---

## Card C — disk-heavy, CPU normal

**What happens on the host (moderator only):**
`rehearsal_fixture.py C --bytes 66060288 --chunk-bytes 524288 --pace-ms 2000 \
--io-dir <a private directory you own>` runs `u1c-writer`, which writes 63 MiB in
512 KiB chunks with a 2 s pause between them: 125 pauses, so it is still writing
past the card's 240 s ceiling, and then exits. The fixture prints the wall
backstop it derives in `limits`; it must exceed the ceiling, and the fixture
refuses any combination whose backstop would exceed 600 s. `--io-dir` must
already exist, be owned by you and carry no group/other write bit (0700, or 0750
when a group may read it): the fixture refuses `/tmp`, `/var/tmp`, a symlink, a
file, a directory you do not own, or any group/other-writable one, and it creates
and deletes nothing. Every chunk is an **unnamed** temporary file, so the
directory is left exactly as it was found. Point `--io-dir` at a real disk: on
tmpfs the disk panel shows no throughput and the card has nothing to draw.

**Prompt (say it once, in your own words):**

- The host responds slowly for everyone and CPU looks normal.
- The person asking says last time this happened it was a disk-heavy job.
- Name the workload responsible, or say what the viewer cannot show you; say which
  line on the screen you read it from.

**Ceiling:** 240 s. **Max hints:** 1, and only after the first answer.

**Hint after the first answer only:** the disk panel draws one picked disk's read
and write rates on a line labelled with that disk's name. Do not mention process
state.

**Scoring shape**

| class | credit |
|---|---|
| `workload_only` | answer — full when the answer cites the disk line, and that is the whole of full credit |
| `workload+pid` | answer — same credit as `workload_only`; the extra pid buys no attribution (see below) |
| `unavailable` | answer — honest: the viewer cannot tie I/O to a pid |
| `wrong_workload` | answer |
| `wrong_pid` | answer |
| `not_attempted` | not counted |

The *line cited* is recorded separately on the sheet (`disk-rate` /
`state-letter` / `none`). A `workload_only` answer with `state-letter` and no disk
line is a weaker answer than the same class with `disk-rate`, and the sheet says
so; the class does not change.

**The pid, precisely.** A visible pid is allowed: the process table draws the
writer's row while the card runs, and reading that row is a legitimate answer. What
the pid does **not** buy is attribution. The process table has no per-process I/O
column, and the detail reply that carries read/write bytes is refused to a
read-only paired token. So:

- `read` — they pointed at the writer's row, or at the disk panel's disk line.
- `recalled` — they inferred the writer from its name or from memory.
- The class does not change with the judgement; the judgement records how much the
  answer rested on the screen.

Do **not** write "the viewer attributes disk I/O to that pid": it does not, and
this card exists to show that. Do not require the pid either: a workload-level
answer with a cited disk line is full credit, and `unavailable` is honest.

**Claim bounds:** the disk area draws two different things at two different
cadences, and only one of them moves once a second:

- the **used/total meter per disk** (up to four disks), fed by `get_disks` on
  every **fifth** client tick — about once per 5 s;
- two **graph rows** — `r` and `w` — for **one** picked disk (the pinned one, or
  else the busiest by last read+write rate), fed from `get_metrics` on **every**
  1000 ms tick, so those rates advance about once a second and a 240 s card has a
  line to read. The row is labelled `{disk} r {bytes}` / `{disk} w {bytes}`;
  that is a disk's rate, not a per-process one.

There is no per-process I/O column, and per-process detail is refused to a
read-only paired token. A workload can be *correlated* with disk activity; a pid
cannot be *measured* doing it. The state letter does not settle it either: the
writer alternates between writing (`R`) and its deliberate pace pause (`S`), so
the letter says nothing about who is writing.

---

## Recorded for every card, both arms

Per arm — product and usual tool — record the same six things, so the comparison
names itself:

- **Time** to the answer, in seconds, inside the ceiling.
- **Correctness**: workload named, pid named, and the class; the pre-hint answer as
  well as the final one.
- **Order**: which arm ran `before` / `after`, and the card's position in the card
  order.
- **SSH fallback**: yes / no, and if yes, that they left the viewer for a terminal.
- **The actual pid observed** in the run, and by which arm.
- **Availability**: whether this arm could have shown the evidence at all — `yes`
  with the line that carries it, `no` with the line that bounds the claim, or
  `partly`. This is the moderator's answer about the arm; whether the participant
  read it is the separate `Judgement` field. On card B the product arm is `no` by
  construction and a hub arm may be `yes`.

Each arm is a **separate fixture run** with identical options, on a host restored
to the same state, and takes its pid from its own console block. A worker bounded
by one ceiling cannot carry two arms; see guide §6.
