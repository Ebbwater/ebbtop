<!-- Draft comment for issue #55, to be posted by the coordinator. Slice #93.
     Audited packet: docs/research/u1/ (5 files) at 417c9a5, plus the edits on
     branch impl/u1-packet-gap-audit. No session was run, no participant was
     recruited, no participant data exists in this branch. -->

## U1 packet gap audit against #55's acceptance (slice #93)

Line-by-line audit of the five packet files (`cards.md`, `consent-form.md`,
`moderator-guide.md`, `recruitment.md`, `scoring-sheet.md`) against every
acceptance checkbox on #55. Every gap below is either closed by a packet edit in
this branch or listed as dropped/owner-gated with its reason. No session was run
and no participant was contacted; this slice ends at ready-to-recruit.

Legend — status: **satisfied** / **partial** / **missing**. Outcome: **fixed**
(packet edit in this branch) / **owner-gated** (needs a human decision) /
**dropped** (reason given).

---

### Checkbox 1

> Proposed first round: five consenting operators, including a Windows viewer, a
> Mac viewer, a terminal-first user and someone already using a monitoring hub.
> These are recruitment targets. Source participants through owner-approved
> channels. Use disposable hosts and fictional data.

| # | Item | Status | Evidence | Outcome |
|---|---|---|---|---|
| 1.1 | Five seats proposed | satisfied | `recruitment.md:9-15` — five seats, seat 5 flex/W2 source | — |
| 1.2 | All four classes seated (Windows viewer, Mac viewer, terminal-first, monitoring-hub) | satisfied | `recruitment.md:11-14` | — |
| 1.3 | The four classes carried onto the sheet as a class, not inferred from seat + tool | missing | header had `Seat`, `Terminal-first?`, `Usual tool` only; no class field, and the tally had no per-class rows | **fixed** — `scoring-sheet.md:16` (`Participant class (issue 55)`, multi-tick, overlap stated) |
| 1.4 | Class floor survives a no-show | missing | nothing stopped a replacement seat from becoming the only holder of a class | **fixed** — `recruitment.md:21-24` |
| 1.5 | Consent, in writing, before any host is touched | satisfied | `consent-form.md` (signable), `moderator-guide.md:255-270` (§4 lists the required contents) | — |
| 1.6 | Owner-approved channels | satisfied as a draft | `recruitment.md:26-40` — four channels with an approval block, `recruitment.md:3-5` "no outreach until the owner approves" | **owner-gated** — see the last section |
| 1.7 | W2 second pool's channel also owner-approved | missing | the second pool was required (`recruitment.md:17-19`) but had no line in the channel list | **fixed** — `recruitment.md:35-37` |
| 1.8 | Disposable hosts | partial | `moderator-guide.md:113-118` described one Linux host; nothing per class, nothing for a macOS host, nothing on who provides or discards it | **fixed** — see checkbox 2.9 and the kit section below |
| 1.9 | Fictional data / no identifiers in artifacts | partial | rules were in place (`recruitment.md:59-69`, `consent-form.md:26-29`, guide §10) but two sheet fields contradicted them and one guide instruction put a live credential in the artifact — see 2.10, 2.11, 2.12 | **fixed** |

---

### Checkbox 2

> Ask each participant to choose the installer for their desktop, install the
> agent on the stated host, pair read-only and reach LIVE. Record wrong
> downloads, prompts requiring help and elapsed time from landing to LIVE.
> Repeat the page-selection task on W2 with fresh participants where possible.

| # | Item | Status | Evidence | Outcome |
|---|---|---|---|---|
| 2.1 | Participant chooses the installer for their desktop | partial | the task started at the product page (`moderator-guide.md:272-279`) but no field recorded *which* installer was chosen or whether it was right for the desktop | **fixed** — `moderator-guide.md:288-290`, `scoring-sheet.md:21` |
| 2.2 | Agent installed on the stated host | satisfied | `scoring-sheet.md:17` (`Agent host`, incl. the `linux-aarch64` refusal), guide §3 | — |
| 2.3 | Who provides the host, and what "disposable" means for a participant-provided one | missing | recruitment offered "provide or accept" (`recruitment.md:46-48`) with no rule reconciling that with "restored or destroyed afterwards" | **fixed** — `moderator-guide.md:171-186` (kit table), `recruitment.md:49-52`, `consent-form.md:13-14`; narrowing to moderator-provided hosts only is **owner-gated** |
| 2.4 | Pair read-only | satisfied | guide §3 "Detect the scope; do not assume it" (real `/pair` enrollment), `scoring-sheet.md:32` | — |
| 2.5 | Reach LIVE | satisfied | `scoring-sheet.md:46-49` (`live / live_with_help / failed / abandoned`) | — |
| 2.6 | Wrong downloads recorded | satisfied per attempt | `scoring-sheet.md:46-49` column, guide §5 | — |
| 2.7 | Prompts requiring help recorded | partial | the column existed but "help prompt" was undefined, and unasked-for moderator help silently contaminated the primary timing measure | **fixed** — `moderator-guide.md:296-300` (definition + `M:` + `contaminated`), `scoring-sheet.md:53-55,58`, install tally now splits `live_with_help` and takes the median over unhelped first-LIVE only (`scoring-sheet.md:201-208`) |
| 2.8 | Elapsed time **from landing** to LIVE | partial | the sheet said "page-open" and "landing" was never defined, so two moderators could start the clock at different instants | **fixed** — `moderator-guide.md:281-286` (landing = first paint of the product page they were sent to; clock starts before the download), `scoring-sheet.md:20,58` |
| 2.9 | **Per-participant-class timing fields** (the explicit #93 check) | missing | no per-class aggregation existed anywhere in the packet; the install tally was one global row | **fixed** — `scoring-sheet.md:210-224`: per-class rows for Windows viewer / macOS viewer / terminal-first / monitoring-hub carrying sheets, LIVE, `live_with_help`, failed, abandoned, wrong downloads, help prompts and median landing→LIVE, with the overlap stated so the rows are not read as additive |
| 2.10 | `POST /pair` reply kept with the sheet | missing (contradiction) | `moderator-guide.md` said "Keep that reply with the sheet"; the reply carries a **live read-only token, the host name and a per-boot nonce** (`crates/ebbtop-agent/src/pairing.rs:82-90`), which the packet's own rules forbid in an artifact | **fixed** — `moderator-guide.md:241-246` (write `scope`, destroy the reply), `scoring-sheet.md:32`, `recruitment.md:67-69`, `moderator-guide.md:457-459` |
| 2.11 | Sheet asked for a fixture **path** | partial (contradiction) | `scoring-sheet.md` header asked for `path ______ sha256`; `recruitment.md:63-65` forbids paths, and a checkout path can carry a username | **fixed** — `scoring-sheet.md:38` (sha256 only, reason given) |
| 2.12 | Sheet asked for the card C `--io-dir` path | partial (contradiction) | same rule, same field | **fixed** — `scoring-sheet.md:40` (mode + owner class, never the path) |
| 2.13 | W2 page-selection task with fresh participants | satisfied | `moderator-guide.md:385-413` (§8), `recruitment.md:17-19` | — |
| 2.14 | W2 fields the guide requires but the sheet had no place for | missing | guide §8 asks for seconds, hint and route; the header had only page reached / start pane / clicks | **fixed** — `scoring-sheet.md:27-29` |
| 2.15 | W2 scope contradiction | missing (contradiction) | the sheet header said "W2 = page selection only" while guide §8 says "same cards" and §9 needs a second independent participant *per card* to advance anything | **fixed** — `scoring-sheet.md:22-23`, `moderator-guide.md:414-418` (a page-selection-only W2 advances no card and is kept out of every decision row) |

---

### Checkbox 3

> Give them matched incidents with different known culprits: a currently busy
> workload, a spike that ended while the desktop was closed, and a disk-heavy
> job. Compare EbbTop with their usual tool. Vary task order, withhold hints
> until the first answer, and record correct workload/process, time to answer,
> SSH fallback and whether the evidence was actually available. Log failures as
> failures, including missing product capability.

| # | Item | Status | Evidence | Outcome |
|---|---|---|---|---|
| 3.1 | Three matched incidents with different known culprits | satisfied | `cards.md` A / B / C, one host shape (`cards.md:3-4`), each card's own `MODERATOR ONLY` block is the answer key (`cards.md:6-11`) | — |
| 3.2 | **Matched incident for the second arm** | missing | nothing said how the usual-tool arm gets its incident; card A's worker holds for one 180 s ceiling and card C is still writing at 240 s, so one run cannot carry two arms, and an arm scored against the other arm's worker would be scored against a stale row | **fixed** — `moderator-guide.md:329-335`, `cards.md:218-220` (separate run per arm, identical options, host restored, pid from its own console block; `not run — no matched incident` otherwise) |
| 3.3 | Compare EbbTop with their usual tool | satisfied | guide §6, per-arm columns on every card block | — |
| 3.4 | The usual tool's own cadence/retention | missing | card B asks what an arm can show from before the attach; a hub that keeps hours of history answers where the product cannot, and with no interval/retention recorded the B comparison cannot be read | **fixed** — `moderator-guide.md:337-341`, `scoring-sheet.md:34-35` |
| 3.5 | Monitoring-hub arm's host | missing | the hub must watch the same disposable host, with its own collector on it; nothing in the packet said so, and nothing covered the case where a participant will not point their own hub at a study host | **fixed in part** — `moderator-guide.md:218-226`; who provides the hub instance in that case is **owner-gated** (until then `hub arm: not run`, never a substituted tool) |
| 3.6 | Vary task order | satisfied | `moderator-guide.md:349-354` (`o1`/`o2`/`o3`), `scoring-sheet.md` order code + `Arm order` per arm | — |
| 3.7 | Withhold hints until the first answer | satisfied | guide §7, every card's "Max hints: 1, and only after the first answer" | — |
| 3.8 | A hint that slips early has somewhere to go | missing | a protocol break had no field, so it could be scored as a clean run | **fixed** — `moderator-guide.md:363-366`, `scoring-sheet.md` hint rows (`early`) |
| 3.9 | Record correct workload/process, time to answer, SSH fallback | satisfied | every card block: `Workload named` / `Pid named`, `Time to first answer (s)`, `SSH fallback` | — |
| 3.10 | **Whether the evidence was actually available** | partial | the sheet's `Judgement` (`read`/`recalled`/`cannot_tell`) records whether the participant *read* a line, not whether the arm *could show* it; `cards.md`'s "recorded for every card" list omitted it entirely | **fixed** — `scoring-sheet.md:89,107,130` (per-arm `Evidence available in this arm`), `moderator-guide.md:377-383` (definition, and why it is not the same question), `cards.md:212-216` |
| 3.11 | Log failures as failures, including missing product capability | partial | product-refused actions had a box (`scoring-sheet.md:61-64`) and §9 counts a missing capability as an obstacle, but nothing recorded *what* the obstacle was, so "the same obstacle" could not be checked across two sheets | **fixed** — `scoring-sheet.md:140-152` (obstacle wording + `Missing product capability?` per task, install task included), `moderator-guide.md:437-444` |

---

### Checkbox 4

> Deliver anonymized task records and a decision for each experiment. Proposed
> prioritization rule: advance an experiment when two independent participants
> encounter the same obstacle and describe a recent real incident where solving
> it mattered. With a small sample, use that rule to select a prototype, not to
> estimate market demand. [Retention request](https://github.com/henrygd/beszel/issues/2806)
> · [Process I/O request](https://github.com/henrygd/beszel/issues/2146)

| # | Item | Status | Evidence | Outcome |
|---|---|---|---|---|
| 4.1 | Anonymized task records | satisfied | guide §10 (destroy the mapping, then combine), `scoring-sheet.md:173-181` (no tally before destruction) | — |
| 4.2 | What is actually delivered | partial | the sheet is the record and "nothing is transcribed into a file", but the deliverable was never named | **fixed** — `moderator-guide.md:457-459` (coded sheets after destruction + the hand tally; nothing else leaves the session) |
| 4.3 | Decision rule quoted and applied | satisfied | `moderator-guide.md:420-435` (§9), `scoring-sheet.md:224-238` | — |
| 4.4 | A decision **for each experiment** | partial | the decision table was per card with no experiment named, and the install task had no row at all | **fixed** — `scoring-sheet.md:240-245` (Install / A / B / C rows, each naming what it decides) |
| 4.5 | The two requests #55 links were not traceable in the packet | missing | neither `beszel#2806` (retention) nor `beszel#2146` (process I/O) appeared anywhere in the five files | **fixed** — `scoring-sheet.md:244-245` maps card B → retention and card C → per-process I/O. The mapping is this audit's reading of #55's bullet and is correctable by the owner. |
| 4.6 | Install-task obstacles reach the rule | missing | an install obstacle (discovery failure, wrong download) had no decision row | **fixed** — `scoring-sheet.md:144`, `moderator-guide.md:443-444` |

---

### The two checks #93 asked for explicitly

**Per-participant-class timing fields.** They did not exist. The packet recorded
seat, terminal-first flag and usual tool, and timed each attempt, but aggregated
nothing by class: the install tally was a single global row. Added
`scoring-sheet.md:210-224` (four class rows, overlapping by construction) and
`scoring-sheet.md:16` (the class field itself).

**Disposable-host kit for every class.** It existed for one case only: a Linux
x86_64 throwaway host (`moderator-guide.md:113-118`). There was no entry for a
macOS-arm64 host, none for the terminal-first class, none for the
monitoring-hub class, and nothing on who provides a host or how it is
discarded. Added `moderator-guide.md:171-238`, covering:

- the kit table (provider, platform, snapshot, SSH account, discard, state dir);
- **Linux x86_64** — the default kit for every class;
- **macOS-arm64** — three facts that change what the participant sees: the
  packaged `agent.env` sets `EBBTOP_AGENT_DISCOVERY=0`, so the host never appears
  in the client's LAN scan and the pairing path is necessarily `manual` (a
  property of the host platform, recorded as the pairing path and never as a
  wrong download); a nonempty token and a loopback/private bind are required, so
  the tokenless loopback rehearsal does not apply; and the installer refuses a
  Mac with no console login. Where no throwaway Mac exists, the Mac viewer sits
  against the Linux host and the sheet records it;
- **Windows viewer** / **macOS viewer** / **terminal-first** / **monitoring-hub**
  — one entry each;
- the **SSH account** for the usual-tool arm only, never used to read the
  fixture's `MODERATOR ONLY` block or its run dir;
- **discard** — what goes with the host, and that a host which cannot be
  restored or destroyed is not used.

---

### Also corrected while auditing (not acceptance gaps)

- `moderator-guide.md:147-155` — the issue-53 scene was described as needing a
  branch copy or held expectations. `docs/i53-scene/` is in `v0.4.4`, the pinned
  release, byte for byte (added by `4524136`); the branch copy is only needed
  for a pin below `v0.4.4`.
- `moderator-guide.md:31-35` — the three constants the cards are scored against
  (`HISTORY_LEN` 300, `EBBTOP_AGENT_PROCESSES_TTL_MS` 500, `disks_every` 5) were
  re-read at `v0.5.3` (`0794230`) and are unchanged, so re-pinning a round does
  not by itself move a card's claim bounds. The pin itself is still a
  round-start decision and is not changed here.
- `moderator-guide.md:476-478` — `.gitattributes` was said to pin "these three
  documents"; it pins `docs/research/u1/*.md`, which is all five.
- `consent-form.md:13-14,54-56` — the form said the test host is one "we
  provide", which contradicted the recruitment question offering a
  participant-provided host; and it did not mention the SSH account a
  terminal-first participant is given for the comparison arm.

Verified while auditing, unchanged and not edited: the pinned fixture blob
`sha256 82fa9fee…e4c5` / `md5 5be6e8c4…61cc` / 65792 bytes matches
`git show HEAD:scripts/research/rehearsal_fixture.py`; the `v0.4.4` tag commit is
`b911b73` as §1 states.

---

### Dropped / owner-gated

| Item | Why it is not closed here |
|---|---|
| Approval of the recruitment channels | Owner decision by design: `recruitment.md` is a draft list with an approval block, and this slice does not recruit. |
| Who provides the monitoring-hub instance when a participant will not point their own hub at a study host | Needs a decision about a hub the study would run; until then the packet says `hub arm: not run` rather than substituting another tool. |
| Whether participant-provided hosts are allowed at all | The packet now restricts them to a VM/container the participant creates for the study and wipes, which is the safe reading of "disposable". Restricting the round to moderator-provided hosts only is a policy call, not an audit finding. |
| The experiment mapping (card B → retention, card C → per-process I/O) | This audit's reading of #55's bullet 4; recorded on the sheet and correctable by the owner. |
| Re-pinning the round from `v0.4.4` to a later release | A round-start decision; the packet already requires the pin to be set then and written on every sheet. |
| Everything that needs a live participant | Out of scope by construction: install times, card answers, hint counts, comparison arms, decision-rule outcomes. No such number appears in this branch. |

---

### Still needs owner approval before any session is scheduled

The channels in `recruitment.md:30-37` are a **draft for owner approval** and
none is ticked:

- [ ] Owner's direct network
- [ ] Homelab / self-hosting communities the owner already belongs to
- [ ] A public post on a surface the owner controls
- [ ] Monitoring-hub community spaces (only where the owner is already present)
- [ ] W2 second pool — channel to be named, and different from the W1 pool's

Until the owner ticks them and the approval is recorded here, nothing is posted,
messaged or invited, and no session is scheduled. That approval is the only
remaining blocker on this slice; the packet side of #55's acceptance is closed
for everything that does not require a live participant.
