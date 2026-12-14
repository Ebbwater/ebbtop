# Spike observations — agent read path (issue #137, parent #56)

The #94 prototype answered "which process burned the CPU while nobody was
looking" from a file written by `ebbtop-agent --spike-record <secs> <path>`.
This slice makes the same recorder an **opt-in feature of the running
agent**, adds one additive WebSocket query for past observations, and settles
retention, token policy and deletion. The wire contract, the eight stored
fields and the measured cost are unchanged from #94.

Evidence for the measurements quoted here: `docs/issue-94-recorder-live-proof.md`.

## Turning it on

`EBBTOP_AGENT_SPIKE_RECORD=1` in the agent environment (or `agent.env` on
macOS, which reads the same key through `--env-file`). Truthy values are
`1`, `true`, `yes`, `on` (case-insensitive); unset, empty, `0` and every
other value keep it **off**.

Off is the default and costs nothing: no thread, no `/proc` walk, no file
is created by the recorder, and the metrics sampling path is untouched. A
test pins that (`recording_off_starts_nothing_and_writes_no_file`).

On starts one background task (`ebbtop-spike-record`) that samples at
1 Hz and writes
`<state>/spike-observations.jsonl` (`<state>` is `EBBTOP_STATE_DIR`,
default `~/services/ebbtop-agent`). The file is created mode `0600`, in a
directory created `0700` if it did not exist. The task restores the
bounded history the file already holds on restart, so an agent restart
does not start blind.

## What is stored

One JSON object per line, per active process per tick — exactly the eight
proven fields:

`ts_ms`, `boot_id`, `pid`, `start_ticks`, `comm`, `workload`,
`cpu_ticks`, `rss_kb`.

- Sampling is 1 Hz (measured 1004.5–1005.1 ms ticks).
- Only processes at **≥ 0.5 % CPU** in the measured window are recorded.
- Identity is `(boot_id, pid, start_ticks)`. A recycled pid has a new
  start time and is a separate identity; no rate is ever measured across
  two incarnations.
- `workload` is the client-compatible key derived from the cgroup path;
  the path itself is not stored.

Arguments, environment, command lines, cwd and other paths are **never
read**, so they cannot be recorded. A test runs a child with a secret in
argv and in its environment and asserts neither appears in the file.

## Bounds

Both caps are enforced in the recorder, oldest-first:

| Bound | Value |
|---|---|
| Span | 1 h (`MAX_SPAN_MS`) |
| Bytes | 16 MiB (`MAX_BYTES`) |

At the rates measured in #94 (6–8 active records/tick at ~188 B each,
**4.1–5.5 MB/h**), the **1 h span cap binds first**. 16 MiB would take
3.1–3.9 h; the byte cap breaks even only at ≥ 4660 B/s, i.e. ~25 active
identities sustained for an hour. The span cap is therefore a
first-class retention rule, not a fallback to the byte cap.

Once a cap binds, whole-file rewrites are throttled to one per
`REWRITE_MIN_TICKS` (10) ticks; the file may lag the ring by up to ten
ticks between rewrites, and the final flush of a clean stop syncs it. A
SIGTERM can therefore leave the file at the last rewrite (or last append).
A write interrupted mid-line leaves a partial final line, which the read
path counts in `records_unreadable` and skips; the complete lines around
it still decode.

## Query: `get_spike_observations`

A plain text WebSocket frame with the literal `get_spike_observations`.
Like `get_container_labels`, it is additive and **version-gated on the
client side**: an agent that predates this slice does not recognise the
text and sends no reply, so a client that sees an older `agent_version`
must not ask and must treat silence as "not supported".

Reply (JSON; large replies are gzipped binary like every other JSON
frame):

```json
{
  "schema": "ebbtop.spike_observations/1",
  "agent_version": "0.5.3",
  "recording": "on",
  "boot_id": "…",
  "bounds": { "max_span_ms": 3600000, "max_bytes": 16777216 },
  "coverage": {
    "first_ts_ms": 1797215303725,
    "last_ts_ms":  1797215311763,
    "ticks": 9,
    "gaps": [[1797215309000, 1797215314000]]
  },
  "identities": [
    {
      "boot_id": "…", "pid": 1870855, "start_ticks": 9563583,
      "comm": "ebb94burner2", "workload": "opencode.service",
      "first_ts_ms": 1797215303725, "last_ts_ms": 1797215311763,
      "samples": 9,
      "peak_delta_ticks": 603, "peak_elapsed_ms": 1005,
      "rss_kb_first": 2804, "rss_kb_last": 2804
    }
  ],
  "records": [ { "ts_ms": 0, "boot_id": "…", "pid": 0, "start_ticks": 0,
                 "comm": "", "workload": "", "cpu_ticks": 0, "rss_kb": 0 } ],
  "records_total": 159,
  "records_truncated": false,
  "records_unreadable": 0
}
```

- `recording` is the switch (`on`/`off`), not whether the file has rows.
  A host turned off after recording still answers with its history and
  `recording: "off"`.
- `bounds` reports both caps so a client never guesses which one shaped
  the data.
- `coverage.gaps` are adjacent sample timestamps more than 2 s apart. A
  tick in which nothing was at ≥ 0.5 % CPU leaves no timestamp, so it
  appears as a gap rather than as empty evidence.
- `identities` are per-incarnation summaries over the **whole** file,
  strongest peak first (ties broken deterministically by pid, start
  ticks, boot id). `peak_delta_ticks`/`peak_elapsed_ms` are the largest
  own-identity CPU delta and its window; `null` when an incarnation has
  fewer than two usable samples.
- `records` is the most recent `MAX_REPLY_RECORDS` (4096) rows in file
  order; `records_total` counts the file and `records_truncated` says
  whether the tail was cut. Per-identity peaks are computed over the
  whole file, so truncation never distorts which identity peaked.
- `records_unreadable` counts lines that did not parse (an interrupted
  final line); they are skipped, never guessed at.
- Every field is `#[serde(default)]`: an older client decodes a newer
  reply, and a newer client decodes an older reply. `schema` is bumped
  only for a breaking reply change.

The read is blocking I/O over at most 16 MiB and runs on the blocking
pool, so it never stalls the metrics path.

## Token policy

**Operator token only.** A paired read-only token is refused with the same
stable, code-free reason as detail and journal:

```json
{"error": "read-only token scope", "request": "observations"}
```

Reason: a record names a process and its workload key and keeps a CPU/RSS
history for processes that may already have exited. The live
`get_processes` snapshot a paired token receives is "what runs now"; this
is a retrospective inventory of what ran, the same class as per-process
detail and journal entries, both already operator-only. A paired
monitoring credential must not become a process-attribution audit trail.
A tokenless agent has no operator credential, so observations are out of
reach there too.

The refusal is journalled once per connection per request class, like the
other scope refusals; the journal line carries the request text, never
the credential.

## Deleting observations

Host-local only:

```
ebbtop-agent --spike-record-clear [--state-dir DIR]
```

It removes the observation file and any stray `.tmp` sibling, and prints
whether there was anything to remove. There is **no remote deletion
surface**: a client with the operator token can read observations but
cannot delete them, so one host cannot erase another host's evidence.
A recorder that is still running notices the deleted file at its next
tick and starts a fresh ring instead of rewriting what was removed.

## Limits the read path must not smooth over

- **Sub-second jobs are unsampled.** First sight of an identity only
  primes its baseline; a job must live across two ticks (~1 s) to get a
  row. A sub-second spike can be absent entirely.
- **Interrupted records are valid but partial.** A killed agent or a
  `SIGTERM` mid-run leaves complete lines only; `records_unreadable`
  counts a partial final line.
- **Equal peaks tie.** Two identities can peak at the same delta; the
  reply orders them deterministically but cannot say one is the culprit.
- **Workload keys are coarse.** Everything launched from one session may
  share a `.service` key; identification rests on `comm` + pid + start
  ticks + delta, not workload alone.
- Both caps can make the file cover less than the full incident window;
  `coverage` and `bounds` say what was retained.
