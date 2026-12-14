# U1 moderator guide — manual packet (issue 55)

Paper packet. There is no scorer, no schema and no CI job. A moderator reads the
session, takes the code from the card, and writes it on the sheet. Aggregation is
hand arithmetic on the sheet's last page, after the code-to-person mapping is
destroyed.

Nothing here is a result: no participant has been observed and no native desktop
rehearsal has run. §11 says exactly what was executed and what was not.

## 1. Pin

Set the pin at the start of each round, from the latest release tag, and
record it on every scoring sheet. The current pin is:

| Artifact | Pin |
|---|---|
| Desktop client and agent the cards describe | released **v0.4.4**, tag commit `b911b73` |
| Fixture bytes | §11 (unchanged since the packet was written) |

The packet was written against v0.4.1. Since then the constants the cards
are scored against have not moved: sample history is still 300 one-second
samples (`HISTORY_LEN`, crates/ebbtop-core/src/history.rs), the process
list cache is still 500 ms (`EBBTOP_AGENT_PROCESSES_TTL_MS` default,
crates/ebbtop-agent/src/envfile.rs), and disk meters still arrive every
5 ticks (`disks_every`, crates/ebbtop-core/src/client.rs). The install
flow gained the tested-values Save gate in 0.4.2; the steps in §3 are
unchanged. Say which build a session ran on; do not claim a build newer
than the pin.

Those three constants were re-read at `v0.5.3` (`0794230`) and are unchanged
there, so re-pinning the round to a later release does not by itself move a
card's claim bounds. Re-pinning is still a round-start decision and the pin
is written on every sheet; this line is only the statement that the bounds
were checked, not a new pin. Anything else a later release changes is
unverified until someone reads it.

## 2. Run the rehearsal fixture

Run one card at a time from the repository root on the disposable Linux host.
For the card-specific options, run the help command below.

```
python3 scripts/research/rehearsal_fixture.py --help
```

Contract, as it runs today:

- **One bounded own workload per card**, same user as the caller, no sudo, no
  service, no port, no EbbTop state or token read or written. Wall and CPU
  budgets plus a byte budget; the parent SIGTERMs then SIGKILLs the process
  group if a run overruns. Every cap is a refusal, never a clamp: an option above
  its cap exits 2 with nothing started.
- **It writes only into a directory it owns.** Cards A and B write no file at
  all. Card C writes every chunk as a `tempfile.TemporaryFile`: unnamed, inside
  one parent directory, removed by the kernel when it closes. The parent
  directory is either the run dir the fixture just created (0700) or an
  `--io-dir` you pass, which must already exist, be owned by you, not be a
  symlink and not be group/other-writable (0700, or 0750 when a group may read
  it). A shared path (`/tmp`, `/var/tmp`) is refused, and the fixture never
  deletes, renames or truncates anything. The audit runs at validation and again
  at launch, and after the run the fixture re-reads the directory and records
  that its entries are unchanged.
- **`--record` creates a new file and refuses an existing one.** Point it at a
  path that does not exist yet; a second run with the same `--record` exits 2
  rather than overwriting the first record.
- **The run dir is left behind on purpose**, at `$TMPDIR/ebbtop-u1-*`, mode 0700,
  holding the fixture's own `job.json`, `handshake.json`, `result.json` and
  `worker.log` — the printed path, which is the only thing a session needs from
  it. Delete it yourself after copying anything you want from it; the fixture
  removes nothing, not even its own directory.
- **Prints the actual worker identity to the console**: kernel `comm`
  (`u1a-busy`, `u1b-spike`, `u1c-writer`), the real `pid` of that run, its start
  instant, and the checks it passed. Then a block headed
  `MODERATOR ONLY — do not read this aloud or show the participant:` with what
  actually ran, what counts as full credit, and what does not.
- **No fixed pid, no fixed number, no expected state letter.** The pid differs on
  every run; take it from the printout of the run that is live, never from this
  document. The card C writer has been observed in both `R` (writing a chunk) and
  `S` (pacing between chunks) on different samples of the same run, so no card may
  be scored against a state letter, and none is required.
- Card B refuses to start unless `--desktop-closed yes` is passed, and then
  proves the pid is gone for the settle window before finishing.
- **The worker must outlive the card's ceiling, so pass a duration that does.**
  Card A's default hold is 45 s against a 180 s ceiling; run it with
  `--hold-seconds 180`, or the row is gone before the moderator can score it.
  Card C's default run finishes in about two seconds on tmpfs; run it as
  `--bytes 66060288 --chunk-bytes 524288 --pace-ms 2000`, which paces 125 chunks
  for 250 s, so the writer is still running past the 240 s ceiling. The derived
  wall backstop it prints in `limits` must cover that, and the fixture refuses any
  combination whose backstop would exceed the 600 s hard ceiling. Card B is the
  exception by design: it must have finished before the participant looks.
- **Record the SHA-256 of the committed script, not of your checkout.** The
  expected value is in §11; it is the hash of the *stored* blob, and a working
  tree checked out with `core.autocrlf=true` hashes differently unless
  `.gitattributes` pinned it. Verify and materialize the exact bytes before a
  session:

  ```
  # From the packet checkout, copy the committed fixture to a fresh private directory.
  rehearsal_dir=$(mktemp -d) && (
    set -e
    git show HEAD:scripts/research/rehearsal_fixture.py > "$rehearsal_dir/rehearsal_fixture.py"
    cd "$rehearsal_dir"
    printf '%s  rehearsal_fixture.py\n' 82fa9feeaaaa86d2eaf78278fb7b26164f2931a6551aacc5d627c648e2aae4c5 | sha256sum -c -
    python3 rehearsal_fixture.py --help
  )
  ```

  Use the verified copy in `$rehearsal_dir` for each card. Record its SHA-256
  on the scoring sheet.

## 3. Disposable host, and the scope it really has

One throwaway Linux x86_64 VM or container, `sudo` only for install, nothing of
the participant's on it, snapshotted before the clock starts. The agent must be
reachable from the viewer the participant sits at.

- Linux x86_64, glibc 2.31 or newer, systemd user session, 4 cores, ~8 GiB.
- Client window **≥ 960 px** wide. Below 640 px the process table drops the
  User, MEM and Workload columns, and the workings of card C are then not on
  screen.
- **The client's live windows, which the cards are scored against.** Two
  cadences, and they are not the same one:
  - The **rate graphs** — the two `r` / `w` rows and the sparklines — come from
    `get_metrics`, which the client requests on **every 1000 ms tick**, so a rate
    line advances about once a second (the installed agent answers a repeated
    metrics sample from a 100 ms cache). This is the line card C is scored
    against, and the reason a 240 s card is workable.
  - The **disk used/total meters** come from `get_disks`, which is requested
    only every **5 ticks** (~5 s, `cfg.disks_every = 5`). Slower, and only the
    meters.
  - Sample history is **in memory only**: at most 300 one-second samples
    (`HISTORY_LEN`), starting empty on attach; the client keeps no sample ring
    on disk. It does write its own **log** — one stats line a minute plus every
    connect and disconnect, rotated at 2 MiB — so "no history on disk" is a
    claim about the sample ring, not about that log. Nothing in it predates the
    attach that would answer card B.
  - The agent answers a repeated process list for 500 ms
    (`EBBTOP_AGENT_PROCESSES_TTL_MS`).
  A card whose ceiling is longer than the worker's own duration scores a row that
  has already left the screen, which is why §2 pins the duration to the ceiling.
- **The observed-session scene is issue 53's, not a new one.** `docs/i53-scene/`
  in this repository (`scenario.json`, three 1366×768 screenshots and
  `i53-observed.json`) is a synthetic Linux host named `harbor-01`, paired
  read-only, with the workload-investigation click the client really performs. Use
  it for what a session is expected to look like and for the read-only notice
  text; do not invent a scene of your own, and do not present its numbers as a
  session result. On `v0.4.1` and on `28a87fc` that directory is **not present**:
  the scene lived on `i53/investigation-scene` (`9ae5b6e`, re-pinned as
  `35b47c8`) and `i53/publication-scene` (`aaff1ca`), neither of which is in a
  release tag. It is present from `v0.4.4` — added by `4524136`, and the pinned
  release carries it byte for byte — so a round on the current pin needs no
  branch copy; a round pinned below `v0.4.4` still has to copy it out, or hold
  the on-screen expectations. Its own `README.md` says which of its claims a
  test renders and which need a GPU.

Two ways to stand the host up:

1. **Product install path** (what the participant is asked to do): released
   README — agent, then desktop app, then **Find agents on this network** →
   six-digit `ebbtop-agent --pair` code → **Test** → **Save and connect** →
   `LIVE`.
2. **Loopback, for checking cards only**: unpack the released agent tarball into
   a scratch directory with its own state dir and bind loopback.
   `./ebbtop-agent --bind 127.0.0.1` starts **tokenless and read-only** on the
   Linux agent only; the macOS agent and every shipped install path require a
   nonempty token, so a Mac rehearsal needs a real one. A tokenless agent can
   never answer on a network.

### The disposable-host kit, per participant class

Issue 55 asks for disposable hosts; this section is how each session host is
built and discarded, for every class. **Disposable** means the host holds
nothing of the participant's and can be thrown away without loss: built for the
session, restored or destroyed after it. Somebody's daily machine is not
disposable and is never used, however convenient.

| Kit field | Value |
|---|---|
| Host provided by | moderator / participant (a VM or container the participant creates for the study) |
| Host platform | `linux-x86_64` / `macos-arm64` |
| Snapshot taken before the clock | yes / no — when |
| SSH account for the usual-tool arm | yes / no — the account name is not recorded |
| Discarded by | restore snapshot / destroy / participant wipes |
| Agent state dir removed | yes / no — `~/services/ebbtop-agent` (Linux), `~/Library/Application Support/ebbtop-agent` (macOS) |

**Linux x86_64 host** — the default kit for every class: one throwaway VM or
container, glibc ≥ 2.31, systemd user session, 4 cores, ~8 GiB, snapshotted
before the clock.

**macOS-arm64 host** — not interchangeable with the Linux kit, and three things
about it change what the participant sees:

- The packaged `agent.env` sets `EBBTOP_AGENT_DISCOVERY=0`, so a Mac host does
  **not** appear in the client's LAN scan and **Find agents on this network**
  will not find it. The pairing path is necessarily `manual`. That is a property
  of the host platform, not a participant error: record it as the pairing path,
  never as a wrong download.
- A nonempty token is required and the bind must be loopback or private, so the
  tokenless loopback rehearsal above does not apply to a Mac host.
- The installer refuses a Mac reached only over SSH with no console login.

  Where no throwaway Mac exists, seat the Mac-viewer participant against the
  Linux host and record `Agent host: linux-x86_64`. The viewer platform and the
  host platform are separate fields and are never forced to match.

**Windows viewer** — the Linux kit. The seat is the viewer's platform, not the
host's.

**macOS viewer** — the Linux kit unless a throwaway Mac exists; then either
host, recorded.

**Terminal-first participant** — seated at a supported desktop viewer (§5), so
the host kit is the one for that viewer. Their usual-tool arm is a terminal over
SSH, so this class needs the SSH account below.

**Monitoring-hub participant** — the hub must be watching the **same** disposable
host, which means the hub's own collector goes onto that host for the session
and comes off with it. Record the hub's sampling interval and how far back its
history reaches: card B asks what an arm can show from before the attach, and a
hub that keeps hours of history answers it where the product cannot. If the
participant will not point their own hub at a study host, the arm runs on a hub
instance the study provides — **an owner decision, not yet made**. Until it is
made, write `hub arm: not run`; never substitute a different tool and call it
the hub arm.

**The SSH account, for the usual-tool arm only.** A study-only account on the
disposable host, created before the clock, with the participant's terminal tool
available, removed with the host. It exists so the usual-tool arm can run (§6).
It is never used to read the fixture's `MODERATOR ONLY` block or its run dir,
and the product arm is never run from it.

**Discard.** Restore the snapshot or destroy the host; the run dir
(`$TMPDIR/ebbtop-u1-*`), the agent state dir, the SSH account and the `/pair`
reply go with it. The sheet records which of the three happened. A
participant-provided host is wiped by the participant and the sheet says so. A
host that cannot be restored or destroyed is not used.

**Detect the scope; do not assume it.** Arm the read-only scope by a real
enrollment: run `ebbtop-agent --pair` on the host, exchange the code with
`POST /pair`, and read the `scope` field of the reply. It is `read_only`. Write
that `scope` value on the sheet and **destroy the reply**: it carries a live
read-only `token`, the host's `host` name and a per-boot `nonce`, and none of
those belongs in a study artifact. Two consequences the moderator records rather
than treats as a mistake:

- A read-only paired token cannot read per-process detail or journal, and cannot
  kill: the pane says detail is unavailable for a read-only paired token and the
  Kill action is disabled. That is the scope the participant was told to use.
- Discovery is IPv4 limited broadcast. A tailnet-only or firewalled host is not
  found by **Find agents on this network**; typing the address is the supported
  path. Record which route was taken.

## 4. Consent, before anything is touched

In writing, before any host is touched, stating: purpose (decide whether a
diagnosis flow is worth building); what is recorded (timings, which line they
read, the code assigned, SSH fallback, usual tool — no screen or audio recording
and no transcript unless separately agreed); that the session is coded, not
anonymous at collection, and who holds the mapping outside any repository; that
the mapping is destroyed after the session and before any record is pooled; the
retention date, on which the sheet is destroyed whether or not analysis is
finished; and that they may stop at any point, including mid-card. Use the
signable form in `consent-form.md` (same folder); the list above is what
it must contain.

Withdrawal is a complete outcome, not missing data: stop, write `withdrew
consent`, destroy the mapping that day, file the sheet as `withdrawn`. It enters
no rate, median or decision.

## 5. W1 — the install task

Participant starts from the public product page on their own desktop. Before the
clock, all four must be true, or record `first_install: no` and why: no agent on
the host (no state directory, no owner unit or LaunchAgent), no credential stored
for this host in the viewer, no desktop shortcut, and the viewer never launched on
that desktop before. A resumed install is a different measurement and is not pooled
with first installs.

Start the clock at **landing**: the instant the participant's browser first
paints the product page they were sent to
(https://www.ebbwater.net/ebbtop/). Issue 55 measures from landing to `LIVE`,
so the clock starts before the download, not at it. Record **which page they
landed on** — a participant who starts on the Releases page, a mirror or a
bookmark is a different measurement, and says so on the sheet.

Record the **installer they chose**, as the page names it, and whether it was the
one for their desktop. A wrong download is counted as wrong only against the
page they actually landed on.

**One row per attempt**; an attempt ends at `LIVE`, at a give-up, or when you
stop them. Record per attempt: outcome, failure point, wrong downloads, help
prompts, pairing path, seconds.

A **help prompt** is the participant asking for help. If you intervene without
being asked, write `M:` in the same cell and mark the attempt's time
**contaminated**: an attempt that reached `LIVE` with moderator help is
`live_with_help`, and its seconds are never averaged with unhelped first
installs.

**Time-to-LIVE is separate and recorded once**: seconds from landing to the
first `LIVE`, plus the attempt that reached it. Failed and abandoned attempts
contribute no time-to-LIVE; count them on their own line.

**Terminal-first participant.** This release ships **no terminal viewer**: the
product's viewer is the Windows and macOS desktop app, and the only terminal-side
program that reads the stream for a human is `ebbtop-probe`, the headless
measurement client (shipped for Windows, buildable from `ebbtop-core` on Linux).
So a terminal-first participant is seated at a supported desktop viewer — the
Windows or macOS app — and that substitution is written on the sheet as a
limitation, not passed off as their native setup. `ebbtop-probe` is used only if
they want to see the raw sample; it is not offered as "the viewer". Never put the
participant on an SSH session to the agent host: SSH to the host is the usual-tool
arm, not the product.

## 6. Comparison arm — their usual tool

Before the clock, their usual tool (btop over SSH, a monitoring hub, another
viewer) is open and working; write which one.

Run the same brief, same card, same ceiling in that tool, immediately before or
after the product attempt. Vary which, and record the order **on both arms**
(`before` / `after`). Record, per arm: seconds, correctness (workload and pid as
observed), SSH fallback, and the actual pid observed. The product rows are not
attributed the usual tool's numbers and vice versa; the comparison names itself
in the write-up or it is not reported.

**Each arm gets its own fixture run.** A card's worker is bounded (§2): card A
holds for its ceiling and card C is still writing at 240 s, so one run cannot
carry two arms. Run the card again for the second arm with the **identical
options**, on the host restored to the same state, and take that arm's pid from
its own console block. If the second arm cannot get a matched run, write
`not run — no matched incident` for that arm; never score an arm against the
other arm's worker.

**Record the usual tool's own cadence.** Its sampling interval and how far back
its history reaches go on the sheet. Card B asks what an arm can show from
before the attach, and a hub that keeps hours of history answers where the
product cannot; without those two numbers the comparison on B cannot be read.

## 7. Cards, order, hints

See `cards.md` for the three cards. Use one host shape for all three so a
difference between cards is not a difference in hardware.

Order must vary, and the easiest card must not come first for someone who has
never seen the viewer:

| Order | Sequence | When |
|---|---|---|
| `o1` | B, A, C | default; unanswerable card first |
| `o2` | C, B, A | disk-shaped first, easiest last |
| `o3` | A, C, B | prior exposure only |

Running a card: say the prompt once in your own words from the card, start the
clock, say nothing else. **Withhold hints until the participant has given a
first answer** — right, wrong or "I can't tell" — then at most one hint, from the
card, recorded with its time. Score the pre-hint answer as well as the final
class. Stop at the first answer or at the ceiling; a session past the ceiling is
a stop, not an answer.

If a hint slips out before the first answer, write `early` on the sheet's hint
line and record it. The pre-hint answer is then not a pre-hint answer, and the
card is a protocol break rather than a clean run. A break is written down, never
quietly scored as if it had not happened.

Evidence: before assigning a class, answer on the sheet — *did I see them read a
line that supports this?* `read` (they pointed at, quoted or scrolled to a listed
row), `recalled` (memory, another window, a guess), `cannot_tell`. Evidence never
changes the class: a class that rests on nothing still stands, and the judgement
records that it rested on nothing. Copy the value character for character; a
paraphrase is a recollection and scores `recalled`. The six classes and what each
one means are in `cards.md` under **The classes, once** — they are the same six on
every card and they are the six tally columns on the sheet.

**Availability is a second question, asked per arm and answered by the moderator,
not the participant:** could this arm have shown the evidence at all? `yes` with
the line that carries it, `no` with the line that bounds the claim, or `partly`.
Issue 55 asks for *whether the evidence was actually available*, which is not the
same thing as whether the participant read it. On card B the product arm is `no`
by construction and a hub arm may be `yes`; those are different findings and the
sheet keeps them apart. Availability never changes the class either.

## 8. W2 — the page-selection task

Issue 55's second bullet asks the page-selection task to be repeated on W2 with
fresh participants. **The page-selection task is this, and only this:** from a
host that is already paired and `LIVE`, the participant is asked to bring up one
named pane — the Workloads pane — starting from whichever pane the client opened
on, without being told where it is. Say it once, in your own words: *"Show me the
workloads this host is running."* Start the clock at the last word and stop it
when the Workloads pane's header is on screen, or at the ceiling below.

Record on the sheet: the pane they were on when asked, the pane they reached
(`workloads`, or `did not reach`), the number of clicks from `LIVE` to it (a
header click counts, a keyboard shortcut counts 0), and the seconds. A session
that reaches the pane by the wrong route is still a reach; write the route.

- **Ceiling 180 s**, one hint after the first attempt at most ("the main screen
  is split into panes, and the one you want has a header").
- **Success** is the Workloads pane on screen inside the ceiling. It is a solved
  task; a solved task is not an obstacle and cannot advance a card (§9).
- Record the **pane they were on when the task was put** (`start pane`) as well
  as the one they reached: on a first session it is the pane the client opens
  on, and a participant who never left it has not selected a page.
- The participant starts from a host already paired and `LIVE`; write
  `install: not_run (W2)` so a blank install row is not read as a failure.
- Nobody who sat W1 sits W2; a repeat by the same person is `repeat`, filed
  separately, never pooled.
- A second recruitment pool, named in the header. Two codes from one channel are
  not independent.
- Same pin, same cards, same prompts, order varied again.
- **Which tasks ran.** The sheet's W2 fields carry the page-selection task; the
  card blocks in the sheet's §2 are filled only if the round also ran the cards
  on W2. A W2 that ran the page-selection task alone advances no card, because
  §9 needs a second independent participant *per card*: write
  `cards: not run (W2)` and keep that sheet out of every card's decision row.

## 9. Decision rule — exactly issue 55

> Proposed prioritization rule: advance an experiment when two independent
> participants encounter the same obstacle and describe a recent real incident
> where solving it mattered. With a small sample, use that rule to select a
> prototype, not to estimate market demand.

Read it as written and apply it to every card, C included: there is no exempt card
and no "informational" obstacle. An obstacle is any point where the participant was
blocked, including a missing product capability; a card they solved is not an
obstacle and cannot advance. Independence means different people, not different
attempts by one person, so W1 alone cannot advance a card however many participants
it has; W2 is checked against the same rule rather than a softer one. A real
incident that was a *different* problem does not corroborate. If a card does not
advance, write which half is missing: the second independent participant, or a
recent same-problem incident.

**Name the obstacle.** "The same obstacle" is checkable only if each sheet names
it: write the obstacle in a few words — the participant's own terms plus your
one-line restatement — and carry that wording into the decision table. Two sheets
count as the same obstacle when the card and the wording agree; if you are not
sure, keep both lines and let the tally decide. A missing product capability is
an obstacle like any other and is written as one (`product cannot show X`), never
as a participant error. An obstacle met during the install task is an obstacle
too, and gets its own row rather than being folded into a card.

## 10. After the session — destroy, then aggregate

1. The consent holder destroys the code-to-person mapping (or its key file) and
   the sheet records the date. From that line the record is anonymous.
2. Only then combine. A sheet marks `mapping destroyed: yes` before its numbers
   may be added to anything; a sheet with a live mapping is filed, not pooled.
3. Aggregate by hand on the last page: per card, counts per class and median
   seconds; installs as first-`LIVE` only, with failed and abandoned attempts as
   counts on their own line.
4. Restore the host snapshot and destroy sheet and mapping on the agreed date,
   finished or not.
5. What is delivered: the coded sheets after the mapping is destroyed, and the
   hand tally on the last page. Nothing else leaves the session — no screenshot,
   no `/pair` reply, no token, no hostname, no run-dir path, no SSH account name.

## 11. Rehearsal: what was executed, and what was not

### The bytes this packet pins

`scripts/research/rehearsal_fixture.py`, as stored in the commit that carries
this guide:

```
sha256  82fa9feeaaaa86d2eaf78278fb7b26164f2931a6551aacc5d627c648e2aae4c5
md5     5be6e8c47f2b6efe28a70afe773761cc
bytes   65792   (LF; no CR in the blob)
```

That hash is of the **stored** bytes, not of a checkout. Verify and materialize
them with the recipe in §2, and record the sha256 on the sheet. `.gitattributes`
pins `text eol=lf` for this file and for `docs/research/u1/*.md` — all five
documents in this folder — so a `core.autocrlf=true` checkout no longer presents
different bytes — but the check in §2 is still the one that counts, because it
reads `git cat-file`, not the worktree.

Everything below this table is a run of **other** bytes and is labelled as such.

Executed, in the fixture worktree, unprivileged, on one Linux host, against the
**rejected first draft** of `rehearsal_fixture.py`
(`md5 62b8ecd85ad90c0ad72f1fe5c2be0669`) — not the file pinned above, and not
reproducible from it: that draft's `--workdir` option no longer exists.

| Card | Options used | Actual worker (comm, pid, start from that run) | Checks |
|---|---|---|---|
| A | `--hold-seconds 4 --scope no` | `u1a-busy`, pid `2520302`, start `2026-12-05T00:02:29.445Z` | 12/12 |
| B | `--spike-seconds 3 --settle-seconds 3 --desktop-closed yes --scope no` | `u1b-spike`, pid `2520538`, start `2026-12-05T00:02:36.175Z` | 12/12 |
| C | `--bytes 8388608 --chunk-bytes 1048576 --pace-ms 800 --workdir <scratch> --scope no` | `u1c-writer`, pid `2520732`, start `2026-12-05T00:02:43.605Z` | 14/14 |

Those pids are what those three runs printed; they are **not** expectations for
the next run and must not be copied onto a sheet as fixed values. Each run's own
console line is the only pid that counts.

What that establishes: all three workers really start, are visible under their own
`comm`, do the bounded work asked for (A spent 4.00 s of CPU at ~100 %, B ran to
completion on its own, C wrote the 8 MiB it was asked for), and are proven absent
afterwards — so a session can be rehearsed with the desktop closed (B) or live
(A, C). It does **not** establish that card C's files are safe to clean up: "C
removed its files" in that draft meant `shutil.rmtree` on whatever directory the
operator had named, which is the defect the corrected fixture replaces with
unnamed temporary files.

**Not executed, and not to be described as observed:**

| Not run | Why | Consequence |
|---|---|---|
| The desktop client rendering | The rehearsal host is headless and the client is a Windows/macOS desktop build. | Every on-screen shape in `cards.md` is read from `v0.4.1` source and its render tests, not from glass. **A native rehearsal on a real desktop is still needed** to confirm them; until it runs, the card is what changes if they disagree. |
| Any human task | No outreach was sent and no participant exists. | There is no install time, card answer, hint, comparison arm or decision-rule result in this packet. |
| macOS and Windows builds | Not available on the rehearsal host. | Every macOS/Windows claim rests on the released README and `docs/platform-macos.md`. |
| The read-only enrollment over `/pair` | Needs a live paired host and a client; the loopback rehearsal started the agent tokenless. | The `read_only` behaviour is quoted from the contract and source, not observed end to end. Do it once by hand before the first session. |
| The viewer over a paired source | Same reason: no desktop client on the rehearsal host. | Timing, the one-second refresh and the state letter on glass are unconfirmed. |

### The corrected fixture

The rehearsal table above was run against the **rejected** first draft of the
fixture (`md5 62b8ecd85ad90c0ad72f1fe5c2be0669`). That draft is not the file in
this commit: its card C deleted the operator's `--workdir` recursively, so a
`--workdir` holding 50 of the operator's own files lost all of them. The fixture
now in the tree writes only unnamed temporary files inside a directory the caller
already owns and never deletes anything, and `--io-dir` / `--record` refuse an
unsafe path instead of using it. The corrected bytes were re-run on one
unprivileged Linux host with the results below; every card's own console block
remains the only answer key.

| Case | Options | Checks | What was measured |
|---|---|---|---|
| A | `--hold-seconds 2 --scope no` | 12/12 | worker spent its CPU, `ps` showed `u1a-busy`, gone afterwards |
| B | `--spike-seconds 2 --settle-seconds 2 --desktop-closed yes --scope no` | 12/12 | ran to completion on its own; absent through the whole settle window |
| C default | `--bytes 4194304 --chunk-bytes 1048576 --pace-ms 100 --scope no` | 15/15 | 4,194,304 bytes into `write(2)`, in its own run dir |
| C supplied | same, with `--io-dir` on a private 0700 directory planted before the run: six top-level names — `thesis-final.txt`, a hardlink alias of it, a pre-existing `chunk-0000.bin`, `sub/` holding `keep.me` and a 4 KiB `deep/archive.tar`, a mode-0444 `locked.txt`, and a symlink `keep.link` | 15/15 | `wchar` delta exactly 4,194,304 B; the whole tree identical afterwards — nine path entries, each unchanged by mode, size, inode, content hash and link target |

Refused, exit 2, nothing started: `--io-dir /var/tmp` and `--io-dir /tmp`
(owned by uid 0), a missing `--io-dir`, a group/other-writable `--io-dir`
(0757 and 0770 refused, 0700/0750 accepted), a symlinked `--io-dir`, a
`--io-dir` that is a file, `--io-dir` on card A, `--bytes` above the cap,
`--chunk-bytes > --bytes`, a `--bytes/--pace-ms` combination whose wall backstop
would exceed 600 s, and card B without `--desktop-closed yes`. A `--record`
naming an existing file exits 2 and leaves its bytes alone (record written at
mode 0600). One card-C run had its `--io-dir` removed mid-run: the worker
stopped with `FileNotFoundError`, the record said `stop_reason: io_error` and the
run exited 1 on a failed check rather than crashing or claiming success. One run
was given an `--io-dir` that was 0700 when validation read it and 0777 a moment
later: the launch-time re-audit refused it (exit 2, `check io_dir_reaudit`) and
the directory was left with no entry added. The card C pacing recipe in §2 was
run for 25 s and stopped by Ctrl-C: exit 130, 6,291,456 of 66,060,288 bytes
written, `stop_reason` a signal, io dir empty afterwards — so the writer would
still have been running at the 240 s ceiling.

**Refusal and failure records carry no path.** Both paths that produce a
record without a launched worker were exercised against the pinned bytes with a
run directory, a private io directory and a record name each carrying a unique
private marker token plus the caller's username:

- **launch-time re-audit refusal** (a directory 0700 when `validate()` read it and
  0777 a moment later, through the real CLI): exit 2,
  `refused: io_dir_reaudit_failed: io_dir_shared`, failed checks
  `io_dir_reaudit` + `request_refused`, directory untouched;
- **worker-start failure** (card A driven with the worker never appearing): exit
  1, the single failed check `worker_started`, whose detail names the comm and
  points at the console, not the run dir.

Scanning both serialized records: the marker token, the marker's basename, the
username and home directory each occur **zero** times, and no JSON string value is
an absolute path. The only `ebbtop-u1-` occurrences are the schema id
`ebbtop-u1-rehearsal/1` and the transient **systemd unit name**
`ebbtop-u1-c-<pid>` in `isolation.unit`, which carries no directory and no
username. The only other path-shaped value the guide's own §2 describes — the
run dir — is printed to the console and never stored.

**Not executed, still:** everything in the table below. A native desktop
rehearsal on Windows or macOS, any human task, and the `/pair` read-only
enrollment end to end are all still unrun, and none of them is claimed here.

Replace this section with what a native rehearsal saw, and delete the claim that it
has not run.
