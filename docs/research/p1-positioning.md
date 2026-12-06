# Issue 53 P1: positioning brief

Scope: [issue 53](https://github.com/Ebbwater/ebbtop/issues/53), first two acceptance
items. The third item, the annotated screenshot, is delivered by
`docs/i53-scene/` (PR #62).

Status: internal. This document states what EbbTop does today and what it does
not do. It does not claim a market. No participant has used the product yet.
That is U1 ([issue 55](https://github.com/Ebbwater/ebbtop/issues/55)).

## 1. The job

One sentence:

> A private Linux host is busy. From my Windows or macOS desktop, name the
> workload and the process that is using the CPU, without opening a shell.

The job has five steps. EbbTop competes on steps 3 and 4.

| step | what the operator does |
|---|---|
| 1 | Learns the host is busy, from an alert, a slow request, or a user report |
| 2 | Picks the host out of the hosts they run |
| 3 | Names the workload: the service or container |
| 4 | Names the process inside that workload |
| 5 | Decides whether to act, and how |

## 2. The operator

- Runs 2 to 20 private Linux hosts: a homelab, a small studio, an agency.
- Works from a Windows or macOS laptop, not from a terminal.
- Reaches the hosts over Tailscale, WireGuard or a LAN.
- Already has one of: btop over SSH, Beszel, a cloud dashboard, or nothing.
- Does not want write access from the desktop. Wants to look, then act
  deliberately.

The operator this product is not for: someone who lives in a terminal, or
someone running hundreds of hosts who needs fleet alerting.

## 3. The job in EbbTop, measured

The fixture is `docs/i53-scene/` (PR #62). It is a synthetic Linux host with two
named workloads, paired read-only. Every name in it is fictional.

The question the scene asks: the machine is at 79.6 % CPU, which process?

| reading | value | source |
|---|---|---|
| host CPU total | 79.6 % | sum of `processes[].cpu_pct` in `scenario.json` |
| `atlas-db` workload | 3 pids, 76.2 % | grouped by `view::workload_key` |
| `atlas-search` workload | 3 pids, 3.2 % | same |
| `init.scope` | 1 pid, 0.2 % | same |
| culprit | pid 2730, `pg-vacuum`, 71.4 % | inside `atlas-db.service` |
| table after one click | `3 of 7` rows | `i53-observed.json` |
| hidden by the filter | `search-api` | `i53-observed.json` |

The operator takes **one click**: the `atlas-db` row in the Workloads pane. The
process table then shows three rows, all belonging to that workload, with the
culprit at the top by CPU share. The read-only token means the session sends no
`get_process_metrics` and no `kill`, and the Kill action is disabled.

Reproduce it headless, no GPU and no window:

```bash
cargo test -p ebbtop-gui --bin ebbtop -- \
  app::tests::i53::i53_click_from_workloads_filters_to_the_culprit --exact
```

Measured on branch `i53/publication-scene` at `aaff1ca`: `1 passed; 0 failed`.
The test re-derives the culprit from `processes` and then compares it with
`expected`, so editing the fixture without redoing the arithmetic fails the
test.

## 4. What the Apple Silicon agent can show

This is separate from the Linux story, and the difference matters for the
position. Source: `docs/platform-macos.md`, read against
`crates/ebbtop-agent/src/metrics.rs` and `crates/ebbtop-core/src/view.rs`.

| capability | Linux agent | Apple Silicon agent |
|---|---|---|
| CPU total and per core | yes | yes |
| Memory, swap, load, uptime | yes | yes |
| Network per interface | yes | yes |
| Disk capacity | per volume | per APFS container, counted once |
| Process list with CPU, memory, user, state | yes | yes |
| Process detail: uid, gid, start time, CPU time | yes | total only |
| Process detail: user/system CPU split | yes | **no**: one accumulated total |
| Per-disk throughput | yes | **no** |
| CPU and disk temperature | yes | **no** |
| GPU | NVML or DRM | **no** for Apple Silicon |
| cgroup path per process | yes | **no** |
| Process logs | journald | **no** |
| Terminate a process | yes | **no** |

The consequence for the job: workload attribution is cgroup based. The macOS
agent sends an empty cgroup for every process
(`crates/ebbtop-agent/src/metrics.rs`, `cgroup: String::new(), // ebbtop:
Linux-only`). `view::workload_key("")` returns the empty key
(`crates/ebbtop-core/src/view.rs:205`) and `view::workload_label("")` renders
that key as `(host)` (`crates/ebbtop-core/src/view.rs:239`).

So on a Mac agent the Workloads pane collapses to one `(host)` row and the job
reduces to a flat process list. Say it plainly in any external material:

> The workload view needs a Linux host. On an Apple Silicon Mac the agent
> reports host metrics and a process list, and the workload grouping is not
> available.

That is a limit of the platform, not a bug. Do not let a screenshot or a
sentence imply the workload view works on a Mac.

## 5. The comparison

Each competitor row is **documented**: it comes from that project's own
documentation, read on 2026-12-05, and not from running the tool here. The
EbbTop row is **observed**, by the test in section 3. Treat the documented rows
as claims to check before they go into public copy.

Sources: btop `README.md` (features and configuration reference); Beszel
`beszel.dev/guide/what-is-beszel` (features and supported metrics); atop
`atoptool.nl` (feature list); Server Box `serverbox.lollipopkit.com/docs`
(main features) and its README screenshots.

| tool | how you reach the host | names the workload | names the process | after the spike ended | basis |
|---|---|---|---|---|---|
| **EbbTop** | app, saved source, read-only token | yes, one click on a workload row | yes, filtered table | **no** | observed |
| **btop over SSH** | `ssh`, then `btop` | no: process list only | yes, sort by CPU | **no** | documented |
| **Beszel** | web hub | yes, per-container CPU history | **no** | yes, history and retention | documented |
| **atop** | `ssh`, then `atop` or `atop -r <log>` | yes, cgroup v2 view | yes, including finished processes | **yes** | documented |
| **Server Box** | desktop or mobile app over SSH | container page, separate from processes | yes, process page | **no** | documented |

Action count for steps 3 and 4, for the same job:

| tool | actions | notes |
|---|---|---|
| EbbTop | 1 click | workload and process in one view |
| btop over SSH | 4 | terminal, `ssh`, `btop`, then read `/proc/<pid>/cgroup` to name the workload |
| Beszel | 3 | hub, system, container history. Stops at the container |
| atop | 4 | terminal, `ssh`, `atop`, then switch to the cgroup view or read the log |
| Server Box | 4 | app, server, processes page, container page separately |

## 6. Where EbbTop adds a step, saves a step, cannot answer

**Saves a step**

- No shell. The operator never types `ssh`, and never runs a second command to
  map a pid to a workload.
- Workload and process are in one view. `btop` and Server Box keep the
  container and process views apart, so the mapping is manual.
- The credential is read-only by construction. A pairing token cannot `kill:`,
  so "look, then decide" is the enforced path rather than a convention.
- No terminal emulator, no font with braille glyphs, no `TERM` setup.

**Adds a step**

- An agent runs on each monitored Linux host. btop and atop need nothing on the
  desktop and are usually one package on the host. EbbTop needs one install per
  host, plus a pairing.
- A new host is a new install. There is no agentless mode.

**Cannot answer**

- **Anything about the past.** There is no history. If the spike ended before
  the operator looked, EbbTop shows the current state and the answer is gone.
  Beszel and atop both answer this case. This is the gap
  [issue 56](https://github.com/Ebbwater/ebbtop/issues/56) exists to close.
- **Per-process disk activity.** Not shipped.
  [Issue 57](https://github.com/Ebbwater/ebbtop/issues/57).
- **Workload attribution on macOS.** No cgroups. Section 4.
- **Alerts.** There are none. Beszel has them.
- **Container lifecycle.** Deliberate. EbbTop is read-only monitoring, with one
  guarded `kill:` path and nothing else.

## 7. The position

> EbbTop is the fastest way to go from a named workload to the process inside
> it, on a Linux host, from a Windows or macOS desktop, without a shell and
> without write access.

It is not:

- a history store. That is Beszel, and later issue 56.
- an alerting system.
- a btop replacement for someone who lives in a terminal.
- a general server manager. Server Box does terminal, SFTP and container
  lifecycle, and EbbTop should not.

The switch argument is narrow and it holds: an operator who already has btop for
live inspection still has to open a shell and read a cgroup path to name the
workload. An operator who already has Beszel can name the container after the
fact but not the process. EbbTop is the only one of the five that does the
workload-to-process transition in one click from a desktop app, and the only one
that enforces read-only access for that job.

## 8. What would falsify this

Run these in U1. Each one can fail.

1. A participant names the culprit in one click, with no hint, in under a
   minute. If they need the SSH fallback, the saving does not exist.
2. A participant does not open a terminal during the task. If they do, the
   shell was not the obstacle we assumed.
3. The cgroup boundary matches what the participant calls "the service". If
   they name a process group or a compose project instead, the Workloads pane
   groups at the wrong level.
4. The read-only pairing is not a usability problem at first connect. If it is,
   the step we saved is spent on the setup.

## 9. What this brief does not establish

- No participant has used EbbTop. Sections 1, 2 and 7 are the operator we
  designed for, not one we observed.
- Every competitor row is documented, not observed. A reviewer who runs those
  four tools may correct the action counts.
- No market size, willingness to pay, or retention claim is made or implied.
- The Mac capability table is read from `docs/platform-macos.md` and the source
  it cites. It is not a native macOS test run. Native results live in the
  `macos-agent` workflow and `deploy/macos/test-agent-live.sh`.

## 10. How to reproduce

```bash
# the fixture, and the answer it claims
sed -n '1,80p' docs/i53-scene/scenario.json
cat docs/i53-scene/i53-observed.json

# the click, headless
cargo test -p ebbtop-gui --bin ebbtop -- \
  app::tests::i53::i53_click_from_workloads_filters_to_the_culprit --exact

# the macOS limits this brief quotes
sed -n '/## Metrics: what is reported/,/^## /p' docs/platform-macos.md

# the empty cgroup on macOS
grep -n 'cgroup: String::new()' crates/ebbtop-agent/src/metrics.rs
```

`docs/i53-scene/` arrives with PR #62. On a tree without that PR, read
`scenario.json` and `i53-observed.json` from the PR itself.
