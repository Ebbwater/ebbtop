# Issue #94 — spike-recorder live identification & cost proof

Evidence for the remaining #94 acceptance items (parent #56): run the
recorder live on this host, induce a known CPU spike, identify the culprit
from the output file alone (offline read path — no GUI, per #94's chosen
interpretation), and measure what recording costs. Prototype and unit
tests already existed in tree; this doc is the live evidence.

- Base commit: `0794230` (branch `impl/ws94-recorder-live`, local only)
- Date: 2026-12-14, ~02:26–02:29 UTC
- Machine: **l-server**, Ubuntu 26.04.1 LTS, Linux `7.0.0-48-generic`
  x86_64, Intel Xeon W-2135 @ 3.70 GHz, `nproc` = 8, 61 GiB RAM
  (`MemTotal` 64 344 600 kB), 4 KiB pages, `CLK_TCK` = 100 (matches the
  recorder's hardcoded `TICKS_PER_SEC = 100`), ~270 processes at run time
- Binary: release build (`cargo build --release --locked -p
  ebbtop-agent`, agent 0.5.3). Scratch files live under
  `/tmp/opencode/ebb94-live/` on this host (not committed).
- The live agent service on this host (port 45976) was not touched. Every
  run used scratch output files; the one server smoke test used loopback
  `127.0.0.1:45999`, `EBBTOP_STATE_DIR` under the scratch dir, and
  discovery disabled, and was stopped afterwards (port verified free).

## 1. Inventory: what the recorder is

Source: `crates/ebbtop-agent/src/recorder.rs`; CLI:
`crates/ebbtop-agent/src/main.rs` (`spike_record_command`, dispatched
before any server startup).

**Invocation** (standalone offline mode of the agent binary — no
listener, no token, nothing served):

```
ebbtop-agent --spike-record <secs> <path>
```

`<secs>` defaults to 30 s if unparseable; `<path>` is the required
positional argument after it. The command primes one sampler pass
(first sight of a process has no CPU rate yet), then every ~1 s samples
`/proc` again, appends active processes to the file, and at the end
prints one summary JSON line (ticks, records, bytes, pass/flush
timings, rewrites, overall peak). There is **no in-server on/off
toggle**: "recording on/off" can only be measured as this standalone
mode vs not running it.

**Recorded** — one JSON line per active process per tick, exactly these
8 fields (pinned by `serialized_fields_are_exactly_the_record`):
`ts_ms`, `boot_id` (from `/proc/sys/kernel/random/boot_id`), `pid`,
`start_ticks` (procfs field 22 — the pid+start identity), `comm`,
`workload` (key derived from the cgroup path, which is never stored),
`cpu_ticks` (utime+stime), `rss_kb` (statm resident pages × host page
size). **Excluded by construction:** arguments, environment, cwd and
other paths — none are read.

**Filter:** only processes at ≥ 0.5 % CPU in the measured window
(`ACTIVE_CPU_PCT`) are recorded; first sight of an identity only primes
its baseline and produces no row.

**Bounds (pilot settings from #56):** 1 h span (`MAX_SPAN_MS`) and
16 MiB (`MAX_BYTES`), oldest-first eviction. File is mode 0600. After
a cap binds, whole-file rewrites are throttled to 1 per 10 ticks
(`REWRITE_MIN_TICKS`); the final flush of a completed run always syncs
file to ring.

**What #94 left undone (the point of this run):** the live scenario —
GUI closed, known job across several samples, job exits, identify
workload + process from the output file; repeats for PID reuse,
restart, unsampled short job, interrupted record, retention cap; and
cost numbers for #56 (bytes/hour at 1 Hz, agent CPU, sampling interval,
eviction order) ending in a ship/revise/defer recommendation.

## 2. Method

Disposable worker: a small C busy-loop binary with a distinctive name
(`ebb94burner` / `ebb94burner2`, comm visible in /proc), 1 thread or 6
threads depending on run. Launched with a secret marker in argv
(`ebb94-secret-arg-do-not-record-7f3a`) and in an env var
(`ebb94-secret-env-do-not-record-9c1b`) to prove neither lands in output.
Identity captured from `/proc/<pid>/stat` field 22 before analysis.
Bystander: an idle `sleep` process for the whole window.

Offline read path: a short Python analyzer over the JSONL file
(independent reimplementation of the peak logic: largest `cpu_ticks`
delta between consecutive samples of one `(pid, start_ticks)` identity).
No recorder code was used to read the file back.

Runs (all recorder invocations are the CLI above; burner starts ~2–3 s
after the recorder so the prime pass is clean):

| Run | Setup | Question |
|---|---|---|
| A1 | recorder 30 s; 1-thread burner 12 s; bystander `sleep` | single-core spike identification |
| A2 | recorder 25 s; 6-thread burner (one pid) 10 s; bystander | dominant-spike identification |
| B | recorder 20 s, no induced worker | idle-host baseline cost/bytes |
| D2 | recorder 16 s; burner 4 s, then **0.3 s** burner, then burner 4 s again | restart incarnations + unsampled short job |
| C | recorder 30 s; burner; `SIGTERM` to recorder at ~8 s (burner still running) | interrupted record |
| E | scratch WS server, loopback 45999, discovery off, scratch state dir | isolation smoke only (recorder needs no server) |

## 3. Identification results (verbatim key outputs)

### A2 — controlled spike is the overall peak, by a wide margin

Burner identity captured live: `pid=1870855 start_ticks=9563583
comm=ebb94burner2` (6 busy workers + main thread). Recorder summary:

```
{"ticks":25,"records":159,"bytes":29853,"pass_us_avg":4776,"pass_us_max":5109,"flush_us_avg":49,"flush_us_max":105,"rewrites":1,"peak_pid":1870855,"peak_start_ticks":9563583,"peak_delta_ticks":603,"peak_elapsed_ms":1005}
```

Offline analysis of `A2.jsonl` alone agrees, and ranks the burner first:

```
top5_identities_by_peak_delta:
  pid=1870855 start=9563583 n=9 comm='ebb94burner2' workload='opencode.service' peak_delta=(603, 1005)
  pid=1320985 start=6024592 n=24 comm='opencode' workload='session-2.scope' peak_delta=(4, 1006)
  ...
watch[burner] pid=1870855 start=9563583 records=9 peak=(603, 1005) comm='ebb94burner2' workload='opencode.service' rss_kb_first=2804 rss_kb_last=2804 ts_first=1797215303725 ts_last=1797215311763 cpu_first=608 cpu_last=5430
watch[bystander_sleep] pid=1870856 start=9563583 records=0 peak=None ABSENT
A2 secrets: secret_arg absent, secret_env absent (grep count 0 for both)
```

Delta 603 ticks / 1005 ms at 100 ticks/s ≈ 6.0 cores for one pid — the
planted workload. The runner-up identity peaked at delta 4 (≈4 % of
one core, ~150× lower). The burner has 9 samples spanning its life and is absent
after it exits; the idle bystander (same start_ticks value, different
pid) never appears. File mode `0600`; keys exactly the 8 record fields;
`boot_id` matches this boot.

### A1 — honest confound: the recorder named the *real* largest spike, not the planted one

With a 1-thread burner (delta ≈101/s) running on this shared host, a
concurrent build's `rustc` (4 threads, delta 400) was the actual largest
spike, and both the recorder summary and the offline analysis put it
first:

```
{"ticks":30,"records":239,"bytes":45994,"pass_us_avg":4384,...,"peak_pid":1869893,"peak_start_ticks":9553152,"peak_delta_ticks":400,"peak_elapsed_ms":1004}
  pid=1869893 start=9553152 n=5 comm='rustc' workload='libpod-255c89a3420bae9780dd4cadf483290e5e7997fc49a5a890c8b32e1eacc354d9' peak_delta=(400, 1004)
  pid=1869848 start=9552773 n=11 comm='ebb94burner' workload='opencode.service' peak_delta=(101, 1004)
  pid=1869849 ... bystander sleep ABSENT; secret arg/env absent (grep 0)
```

This is the right behaviour for a culprit finder (it reports the
host's real peak, and the planted job is still correctly recorded with
its own identity), but note the consequence for the #56 scenario: on a
busy host the "peak" is whoever burned most, and a 1-core culprit loses
to any multi-threaded bystander build. A2 shows the planted job wins
when it is genuinely dominant.

### D2 — restart incarnations stay separate; 0.3 s job is unsampled

Two sequential 4 s burner incarnations (pids 1871012 / 1871074,
different start_ticks) each got exactly 3 records with peak
`(101, 1004)` under their own identities — never merged. The true
0.3 s job (pid 1871059, start_ticks captured live) is **absent**, as
designed: first sight only primes, so a job must live across two tick
samples (~1 s apart) to be recorded at all. Sub-second spikes are
invisible to this recorder — a stated limitation, directly observed.

Tie note: both incarnations peaked at exactly 101; the summary's
`peak_pid` named burner2. `overall_peak` iterates a `HashSet`, so
equal-peak ties resolve arbitrarily. The file itself still shows both
identities at equal peak to a human reader.

### C — interrupted record stays readable

`SIGTERM` at ~8 s (no summary line — stdout empty, exit 143): the file
held 49 complete JSON lines over 8 distinct timestamps, the burner was
the top identity (delta 101), and the last-flush timestamp was 284 ms
before the kill. Per-tick appends mean an interrupt loses at most the
in-flight tick — *when no cap has bound*. If eviction had been active,
the throttled-rewrite lag (up to 10 ticks) applies and no final sync
runs on signal death; that path is unit-tested for the completed-run
case only (`rewrites_throttle_after_cap_binds_and_final_flush_syncs`).

### E — scratch server smoke (isolation only)

```
EBBTOP_STATE_DIR=/tmp/opencode/ebb94-live/agent-state \
EBBTOP_AGENT_DISCOVERY=off EBBTOP_BIND=127.0.0.1 \
ebbtop-agent --port 45999 &
→ state directory: /tmp/opencode/ebb94-live/agent-state
→ discovery disabled; Listening on ws://127.0.0.1:45999/ws
ebbtop-agent --probe 127.0.0.1:45999 → probe: ok frames=1
```

Server stopped; 45999 verified free afterwards; live 45976 untouched
throughout. (The recorder itself needs no server.)

## 4. Cost measurements

Method: (a) recorder's own per-tick timers in its summary JSON —
`pass_us` (sampler `/proc` walk) + `flush_us` (append/serialize/flush,
timed from before `append_rows`); (b) external `/usr/bin/time -v`
(user+sys CPU and max RSS of the recorder process) over the same
window; (c) file bytes ÷ wall time. Tick period measured from distinct
`ts_ms` values: **1004.5–1005.1 ms** in every run (1 s sleep + pass).

| Run | Wall | Records | Bytes | MB/h (≈MiB/h) | pass+flush avg | CPU % of 1 core (time -v) | CPU % of 8-core host | Max RSS |
|---|---|---|---|---|---|---|---|---|
| A1 spike+concurrent | 30.14 s | 239 | 45 994 | 5.49 (5.24) | 4384+45 µs | 0.43 % (0.13 s) | 0.054 % | 5992 KiB |
| A2 spike 6-thread | 25.12 s | 159 | 29 853 | 4.28 (4.08) | 4776+49 µs | 0.44 % (0.11 s) | 0.055 % | 5508 KiB |
| B idle host | 20.10 s | 140 | 26 283 | 4.71 (4.49) | 4852+53 µs | 0.45 % (0.09 s) | 0.056 % | 5652 KiB |
| D2 incarnations | ~16.1 s | 99 | 18 667 | ~4.18 (~3.99) | 4259+44 µs | — (no time -v) | — | — |
| C interrupted | ~8.0 s | 49 | 9 247 | ~4.14 (~3.95) | — (killed) | — | — | — |

Readings, stated only as far as measured:

- **CPU:** recorder cost ≈ **0.43–0.49 % of one core** (≈0.055 % of
  this 8-core host), internal timers and external `time -v` agree.
  Spike vs idle windows differ by <0.05 pp — the cost is the `/proc`
  walk over ~270 pids at 1 Hz, not the workload. Flush is 44–53 µs/tick
  (~1 % of the pass). No recording-off server baseline exists to
  compare against (standalone mode only, §1); "off" here is the idle
  recorder run and the trivial fact that a non-running recorder costs 0.
- **Disk:** 6.1–8.0 records/tick at ~188 B/record ⇒ **~4.1–5.5 MB/h**
  at observed activity. Burner intensity does not drive bytes (one
  record per identity per tick; A2's 6-thread burner cost the same
  bytes as A1's 1-thread one — A1 was higher only because concurrent
  `rustc`/`cc1` added identities).
- **Retention caps (extrapolated, not observed live):** at the measured
  rates, 16 MiB would take **3.1–3.9 h**, so the **1 h span cap binds
  first** on this host. Breakeven needs ≥4660 B/s ≈ **25 active
  records/tick sustained for an hour**. That contradicts the recorder
  header's expectation that the byte cap binds long before the hour —
  true only on hosts with ≳25 processes ≥0.5 % CPU at all times. The caps
  and oldest-first eviction order themselves are covered by unit tests
  (below), not by this live run.
- **RSS:** recorder process max RSS 5.5–6.0 MiB (`time -v`), dominated
  by the binary/runtime, roughly constant across runs.

## 5. Tests

Existing recorder tests (exact names, `cargo test -p ebbtop-agent
--locked recorder` → **9 passed**):

`span_cap_evicts_oldest_first`, `byte_cap_evicts_oldest_first`,
`pid_reuse_identities_stay_separate`,
`serialized_fields_are_exactly_the_record`,
`flush_after_eviction_rewrites_without_stale_lines`,
`rewrites_throttle_after_cap_binds_and_final_flush_syncs`,
`rss_conversion_uses_host_page_size`,
`coverage_reports_gaps_over_two_seconds`,
`workload_key_matches_the_client_derivation`.

Full agent suite (`cargo test -p ebbtop-agent --locked --no-fail-fast`):
271 passed, 1 ignored, **1 failed** —
`discovery::a_broadcast_probe_reaches_an_all_interfaces_socket`
(broadcast UDP probe unanswered on this host; reproduced 3× total,
twice in isolation). No code was changed in this branch, so this failure is present at
HEAD in this environment and is unrelated to the recorder; flagging it
for the coordinator, not fixing it here.

No new test added: the live proof exposed no correctness gap in the
tested logic. The behaviours it newly showed — prime-on-first-sight
hiding sub-second jobs, arbitrary equal-peak ties, coarser `workload`
grouping (§6) — are properties of the current spec, documented below
for a coordinator decision rather than pinned by a test.

## 6. Limitations & what was NOT proven live

- **PID reuse:** not forced live (pid_max 4 194 304; sequential
  allocation makes same-pid reuse impractical to arrange here). Logic
  is unit-proven (`pid_reuse_identities_stay_separate`) and D2 shows
  distinct identities for distinct incarnations, but a same-pid/
  new-start live capture remains undone.
- **Retention caps / eviction:** extrapolated only (§4); reaching
  16 MiB live would take hours. Unit tests cover both caps, eviction
  order and rewrite throttling.
- **GUI scenario:** not exercised — identification was proven from the
  file alone with an independent offline reader, which #94's chosen
  interpretation accepts. No GUI read path exists.
- **Workload key coarseness:** everything launched from this shell
  session shares `workload='opencode.service'` (the burner and the
  recorder itself) — workload alone does not identify; identification rests
  on comm + pid + start_ticks + delta. Container/service workloads
  identify better (`libpod-…`, `tailscaled.service` seen in A1/B).
- **Peak semantics:** per-identity peak CPU rate; a multi-process
  workload's aggregate is not computed, ties are arbitrary (§3 D2),
  and the recorder can record *itself* when its own pass crosses
  0.5 % (seen in run B: an `ebbtop-agent` identity under
  `opencode.service`).
- **Tick rate:** `TICKS_PER_SEC = 100` is hardcoded; correct here
  (`CLK_TCK`=100) but unverified on other hosts. Sampling is 1 Hz
  nominal (measured 1005 ms).
- **Interruption under a bound cap** (§3 C) and **agent-restart**
  semantics have no live/server-integrated meaning yet — the recorder
  is a standalone mode, not a server feature; retention defaults,
  read-only token access to past observations and deletion behaviour
  (#56) are all still undecided.

**Recommendation:** *ship the approach to a GUI read-path slice*
(identification proven live, cost ≈0.45 % of one core and ~4–5 MB/h at
observed rates are affordable), but *revise before any user-facing
release*: settle server integration + on/off semantics, retention
defaults in light of the span-before-bytes measurement, sub-second
blindness, tie-breaking, self-recording, and the #56 privacy
(token access/deletion) questions. A GUI slice should be filed on ship
per #94 — that filing is the coordinator's, not done here.

---

## DRAFT FOR COORDINATOR — comment text for issue #56 (not posted)

> **Recorder live proof (#94 slice): identification works from the file
> alone; cost ≈0.45 % of one core.**
>
> Ran the in-tree prototype (`ebbtop-agent --spike-record <secs>
> <path>`, 1 Hz, ≥0.5 % CPU filter, 1 h / 16 MiB caps) live on l-server
> (8-core Xeon W-2135, Ubuntu 26.04, ~270 pids) against a disposable
> multi-threaded burner with a distinctive comm, plus an idle bystander.
>
> - **Identification (offline read of the JSONL, no GUI):** the planted
>   6-thread job was the overall peak — pid+start_ticks matched the
>   live-captured identity exactly, delta 603 ticks/1005 ms (≈6 cores)
>   vs runner-up 4. The idle bystander never appears (below the 0.5 %
>   filter). A 1-thread planted job was recorded correctly but a
>   concurrent 4-thread `rustc` legitimately out-peaked it — the file
>   reports the host's real peak, per-identity.
> - **Repeats:** process-restart incarnations stayed separate
>   identities; a 0.3 s job is unsampled by design (prime-on-first-
>   sight — sub-second spikes are blind spots); SIGTERM mid-record
>   left a valid partial JSONL with the burner on top. PID reuse and
>   the retention caps are unit-proven (9 recorder tests green), not
>   forced live — 16 MiB is ~3–4 h away at measured rates, so the 1 h
>   span cap binds first unless ≥~25 processes are ≥0.5 % CPU
>   sustained (contrary to the prototype header's assumption).
> - **Cost (1 Hz):** sampler+flush 4.3–4.9 ms/tick ≈ 0.43–0.49 % of one
>   core (0.055 % of the 8-core host), spike and idle alike; flush is
>   ~50 µs/tick. Disk growth 4.1–5.5 MB/h at 6–8 active records/tick
>   (~188 B/record) — driven by active-identity count, not spike size.
>   Recorder max RSS ~5.5–6 MiB. Output is exactly the 8 agreed fields,
>   mode 0600; argv/env secret markers never appear.
> - **Not yet:** GUI read path (offline file proven), in-server
>   integration/on-off toggle, retention defaults, read-only token
>   access to past observations and deletion (#56 adoption items);
>   workload keys are coarse for same-service processes (identification
>   rests on comm+pid+start).
>
> **Recommendation: ship to a GUI read-path slice; revise the items
> above before any user-facing release.** Full method, commands and
> numbers: `docs/issue-94-recorder-live-proof.md`.

<!-- coordinator: post the block above (without this marker) on #56 if accepted -->
