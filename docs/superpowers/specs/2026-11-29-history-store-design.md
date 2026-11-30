# EbbTop history store - design (2026-11-29)

Status: proposed. No code yet. This document decides where history lives, what
it costs, and how the UI reads it.

## 1. Problem

EbbTop keeps 300 samples per series in memory, about 5 minutes at 1 s
(`crates/ebbtop-core/src/history.rs`). Everything before that is lost on
restart, on reconnect, and on switching hosts. The product can answer "what is
happening now" and nothing else.

The improvement swarm ranked durable history as the highest-leverage move,
with one unresolved question: does it live on the client or on the agent?

## 2. Decision

Split by time horizon.

| Tier | Where | Horizon | Resolution | Purpose |
|---|---|---|---|---|
| Live | client RAM | 10 min | 1 s | existing graphs, detail |
| Recent | client disk | 7 days | 15 s | scrubber, incidents |
| Long | client disk | 30 days | 60 s | trends, forecast, reports |
| Bridge | agent RAM and disk | 24 h | 60 s | backfill after the client was closed or asleep |

Rules:

1. **The client is the system of record.** It owns the long history, the
   query UI, retention and deletion.
2. **The agent keeps only a bounded aggregate bridge.** No process names, no
   command lines, no per-workload rows, fixed size under 1 MB. It exists so a
   client that was closed overnight can recover host-level history on
   reconnect.
3. **No database dependency.** The client uses append-only segmented logs.
   `redb` and SQLite were considered and rejected in section 5.
4. **Recording is local and silent.** No upload, no telemetry, no account.

This resolves the swarm disagreement: the intelligence strand gets history
that survives the client being closed, and the architecture strand's objection
to agent-side long-term storage is honored because the agent never becomes the
long-term store and cannot grow without a fixed cap.

## 3. Non-goals

- Per-process history for every process. Only the top workloads and selected
  PIDs while the window is open.
- Cross-host aggregation or a shared server.
- Tamper-evident or encrypted-at-rest history. Disk encryption is the
  operator's choice.
- Querying history from a read-only paired client. History is client-local.
- A generic metrics database. This is a bounded ring, not Prometheus.

## 4. What is stored

Per host, per sample:

- CPU total average and maximum in the bucket.
- Memory and swap percent.
- Load average 1 minute.
- Network receive and transmit bytes per second, summed over interfaces.
- GPU utilization and VRAM percent when present.
- Up to 4 disks: mount identity hash, free bytes, total bytes.
- Up to 6 workloads: workload identity hash, CPU percent, RSS.
- Flags: gap start, clock jump, backfill, partial bucket.

Per host, as events:

- Process start and exit, with pid, `start_time_ms`, name, workload hash.
- OOM kill, unit restart, agent boot, client connect and disconnect.
- Gap start and end with duration.
- Clock jump with old and new sample time.

Not stored:

- Command lines, environment, cwd, open files.
- User names, unless they already appear in a process name.
- Tokens, source URLs, addresses.
- Anything from a process detail response.

## 5. Why segmented logs, not redb or SQLite

| Option | Why not |
|---|---|
| SQLite | Adds a C dependency to a Windows build that is deliberately C-free |
| redb | Pure Rust and workable, but brings compaction, schema migration and a new dependency for an append-only workload |
| Custom segments | Retention is deleting a file, crash recovery is truncating a partial tail, and a time range is a sequential read of a few MB |

The query pattern is fixed: give me points between two times at a chosen
resolution. There is no join, no ad-hoc SQL and no concurrent writer. A
segmented append-only log is the smaller and more predictable design. If the
query surface grows, the `Store` trait in section 7 can be reimplemented
without changing callers.

## 6. File layout

Root: `dirs::data_local_dir()/ebbtop/history/`, the base the client already
uses for its log and support summary, so history never lands in the config
tree. On Windows this is `%LOCALAPPDATA%\ebbtop\history`; on macOS
`~/Library/Application Support/ebbtop/history`; on Linux
`~/.local/share/ebbtop/history`. Config stays in `config_dir`, history does not.

```
history/
  <host_id>/
    host.json                  # label, first_seen, last_seen, agent_version
    workloads.json             # hash -> workload name dictionary
    disks.json                 # hash -> mount point dictionary
    events/
      20261129.seg
    t15/
      20261129-<bootnonce>.seg
    t60/
      20261129-<bootnonce>.seg
  _orphans.json                # host ids with no config source, age-pruned
```

- Directories are mode 700, files mode 600 on Unix.
- `host_id` is 128-bit random hex generated once when a source is added, not
  derived from the URL. It survives URL edits and token rotation.
- Existing sources gain an `id` field on first load. For a source that has no
  id, derive `sha256(name + url)` once and persist it. This needs no new
  dependency because the GUI already has `sha2`.
- If a config is deleted, the host directory becomes an orphan and is pruned
  after 30 days. It is never deleted on the first failed load.

### Segment header, 64 bytes

```
magic[8]        "EBHIST1\0"
version         u16
tier            u16   (1 = 15 s, 2 = 60 s)
record_size     u16   (256)
flags           u16
host_id         [16]u8
boot_nonce      u64
created_ms      u64
reserved        [16]u8
```

### Record, 256 bytes, little endian

```
t_ms            u64
flags           u16   bit0 gap_start, bit1 clock_jump,
                      bit2 backfill, bit3 partial
workload_count  u8
disk_count      u8
cpu_avg         f32
cpu_max         f32
mem_pct         f32
swap_pct        f32
load1           f32
net_rx_bps      u64
net_tx_bps      u64
gpu_util        f32
gpu_mem_pct     f32
workloads[6]    { hash u64, cpu f32, rss_mb u32 }   96 bytes
disks[4]        { hash u64, free_bytes u64, total_bytes u64 }  96 bytes
checksum        u64   FNV-1a over the preceding 248 bytes
```

- Fixed size makes a partial tail detectable by length and by checksum.
- The checksum detects corruption, not tampering. There is no adversary in
  this threat model.
- Unused workload and disk slots are zeroed. Readers use the counts.
- A record is written once and never updated.

### Events

Variable-length, length-prefixed records in `events/YYYYMMDD.seg`:

```
len u32, kind u8, t_ms u64, pid u32, start_time_ms u64,
name_len u16, name bytes, workload_hash u64, detail_len u16,
detail bytes, checksum u64
```

Events are capped at 50,000 per host per day. Beyond the cap, the oldest
events for that day are dropped and one `events_truncated` event is written.

## 7. Client store API

New module `crates/ebbtop-core/src/history_store.rs`. No GUI types, no new
dependencies, sync API. The GUI owns a writer thread and calls it; the probe
can reuse it.

```rust
pub struct Store { /* root, host_id */ }

impl Store {
    pub fn open(root: &Path, host_id: &str) -> Result<Store>;
    pub fn append(&mut self, sample: &Sample) -> Result<()>;
    pub fn append_event(&mut self, event: &HistoryEvent) -> Result<()>;
    pub fn query(&self, q: &Query) -> Result<Series>;
    pub fn since_last_look(&self, last_seen_ms: u64) -> Result<LookBack>;
    pub fn disk_forecast(&self, mount_hash: u64, now_ms: u64) -> Option<Forecast>;
    pub fn usage(&self) -> Usage;
    pub fn prune(&mut self, now_ms: u64) -> Result<PruneReport>;
    pub fn clear(&mut self) -> Result<()>;
}

pub struct Query {
    pub from_ms: u64,
    pub to_ms: u64,
    pub max_points: usize,   // clamped to 2000
    pub tier: TierChoice,    // Auto, T15, T60
}
```

`TierChoice::Auto` picks 15 s for ranges up to 7 days and 60 s beyond. If the
requested range exceeds the retained data, the oldest available point is
returned with a `truncated_before_ms` field rather than an error.

Writer rules:

- One bounded channel from the poll loop to the writer thread, capacity 1024.
  If full, drop the oldest sample, increment `dropped`, and write one gap
  event. The poll loop never blocks on disk.
- Batch records and call `sync_data` at most every 5 s. A crash loses at most
  5 s.
- Skip cache repeats. `State::apply` already detects them; the recorder is
  fed only new `sampled_at_ms` values.
- Rotate a segment when the UTC day changes, the boot nonce changes, or the
  segment reaches 32 MB.
- Before writing, prune if usage is over budget. Prune oldest day files
  first, then oldest tiers, then refuse the write and surface a status note.

## 8. Agent bridge ring

The agent adds an optional fixed ring, disabled with
`EBBTOP_AGENT_HISTORY=0`. Default on.

- In memory: 600 one-second aggregate points, about 40 KB.
- On disk: 1440 one-minute aggregate points per boot, 64 bytes each, about
  96 KB. One file per boot, named by boot nonce, preallocated with
  `set_len` so it cannot grow.
- Keep the two newest boot files, delete older ones. Hard cap 256 KB.
- Aggregate fields only: cpu, mem, swap, load, net rx/tx, minimum disk free,
  GPU util and VRAM. No workloads, no process names, no disks by mount.
- Write with `pwrite` at a rotating slot, `sync_data` once per minute.
  A checksum per record marks a torn write. On open, keep valid records and
  start a new segment after the first bad one.
- The ring is served only over the existing authenticated WebSocket. It adds
  no listener, no file served by HTTP, and no new network surface.

### `get_history` request

Control-plane JSON, additive, consistent with the repo's rule that host-level
facts are JSON and bulk process rows are protobuf.

```
get_history:<from_ms>:<to_ms>:<step_ms>
```

Response, gzipped by the existing frame path when over 768 bytes:

```json
{
  "from_ms": 0,
  "to_ms": 0,
  "step_ms": 60000,
  "boots": [{"boot_nonce": 0, "start_ms": 0}],
  "points": [
    {"t": 0, "cpu": 0.0, "mem": 0.0, "swap": 0.0, "load1": 0.0,
     "rx": 0, "tx": 0, "disk_free_min": 0.0, "gpu": 0.0, "gpu_mem": 0.0}
  ]
}
```

Limits:

- `step_ms` is clamped to at least 1000 and at least the tier resolution.
- Range is clamped to 24 hours and 1440 points.
- `from_ms > to_ms` returns a structured error, not an empty list.
- Read-only paired tokens are allowed: the response contains no process or
  command data.

Client behavior on connect:

1. Read the last stored `t_ms` for the host.
2. If it is older than 60 s, request `get_history` from that point.
3. Write returned points into the 60 s tier with the `backfill` flag.
4. Never fabricate 15 s points from 60 s backfill.

## 9. Clock and identity

- Sample time is the agent's `sampled_at_ms`. Client receive time is stored
  only in the live state, not in history.
- A clock jump is detected when `t` moves backwards or by more than 10
  minutes from the previous sample. On a jump: close the segment, write a
  `clock_jump` event with both times, start a new segment, and never
  interpolate across the boundary.
- `boot_nonce` from metrics marks a boot boundary. A change closes the
  segment and records an `agent_boot` event.
- Cross-host graphs use agent sample time. If a host's clock is known to be
  skewed, the UI labels it rather than silently correcting it. A future
  handshake can estimate offset; it is not part of this design.

## 10. Downsampling

The writer keeps the last 10 minutes of 1 s points in memory. When a bucket
closes, it writes one aggregate:

| Tier | Bucket | Keep avg | Keep max | Keep min |
|---|---|---|---|---|
| t15 | 15 s | cpu, mem, swap, net, gpu | cpu | disk free |
| t60 | 60 s | same | cpu | disk free |

Maxima are preserved because a 15 s average hides the spike that caused the
incident. The UI draws the average line and can show the max as a faint band
or a peak marker.

`max_points` downsampling at query time uses the same rule: average the
values, keep the maximum CPU and minimum disk free per output bucket.

## 11. UI surfaces

**Timeline scrubber.** One shared ruler for CPU, memory, net, disk, GPU and
workloads. Live sits at the right edge. Dragging left freezes a crosshair and
shows every series at that instant. A `LIVE` button returns to now. The
existing 60 s / 5 min window control stays for the live view; the scrubber
adds 1 h, 24 h, 7 d and 30 d presets.

**Since you last looked.** On the first frame after a gap longer than 60 s,
show a dismissible strip: peak CPU and when, memory growth, top growing
workload, processes that exited, OOMs, disk change, and gap duration. This is
the highest-value surface and the first one to ship.

**Gap bands.** Hatch the exact interval where no samples exist. Never draw a
straight line across a gap.

**Storage panel.** Settings shows location, per-host and total usage, oldest
sample, recording on/off, retention days, and Clear history. Clear requires
confirmation and deletes only this client's files.

## 12. Failure modes

| Failure | Behavior |
|---|---|
| Disk full | Prune oldest day files, retry once, then stop recording and show a status note. Live view is unaffected |
| Corrupt record | Truncate at the first bad checksum, write a gap event, continue with a new segment |
| Partial tail | Truncate to the last whole record |
| Writer channel full | Drop oldest, count it, write one gap event |
| Clock jump | New segment, explicit event, no interpolation |
| Agent reboot | New segment keyed by boot nonce |
| Newer schema | Open read-only, show "history from a newer EbbTop", never delete |
| Missing host id | Derive once from name and url, persist, do not orphan the directory |
| Source deleted | Mark orphan, prune after 30 days |
| History disabled | No writer thread, no files, no error |

## 13. Privacy and security

- Files contain hostnames, process names, workload names and mount points.
  They do not contain command lines, environment, tokens or addresses.
- Directories 700, files 600. No encryption at rest; document that the
  operator's disk encryption is the control.
- History never leaves the machine. There is no upload path in this design.
- The agent ring contains only the aggregates already sent over the
  authenticated WebSocket. It adds no new disclosure.
- `get_history` is available to read-only tokens because it has no process
  detail. Command lines and journal remain operator-only, per issue #21.
- A grep test asserts that no token, URL or command line appears in a
  generated history tree.

## 14. Migration and compatibility

- Config gains a `history` block with serde defaults: enabled true,
  `retention_days` 30, `max_mb_per_host` 40, `max_mb_total` 800. Old configs
  load unchanged.
- Sources gain `id`. Missing ids are derived and written back once.
- Existing in-memory rings are unchanged. The store is additive; a build
  without it still works.
- Segment version 1 is frozen once shipped. A future version writes a new
  magic or a new tier directory rather than rewriting old records.
- Agent without `get_history` support: client skips backfill and records only
  while connected. No error is shown beyond the normal version skew note.

## 15. Performance budgets

| Operation | Budget |
|---|---|
| Append one record | under 0.2 ms amortized, off the UI thread |
| `sync_data` | at most once per 5 s |
| Query 24 h at 60 s | under 10 ms |
| Query 30 d at 60 s | under 50 ms |
| Memory, writer and query | under 4 MB |
| Disk, defaults | about 22 MB per host, 40 MB cap |
| Startup scan, 20 hosts | under 100 ms |
| Live frame cost | unchanged, target still under 1 ms p95 |

## 16. Testing

Unit:

- Record encode and decode round trip, including zeroed slots.
- Checksum corruption and partial-tail truncation.
- Retention deletes only expired segments and never the current one.
- Downsampling preserves maximum CPU and minimum disk free.
- Tier selection at 10 min, 7 days and 30 days.
- Clock jump, boot nonce change, and gap flags.
- Orphan pruning and missing host id migration.

Integration:

- 60 s agent and client run, then client restart, then `since_last_look`
  returns the gap and the events.
- 15 s simulated disconnect produces one gap band and no fabricated points.
- Agent `get_history` returns at most 1440 points and clamps a 48 h request.
- Read-only token can call `get_history` and still cannot call detail.
- Fill the per-host cap and confirm oldest-first eviction.
- Corrupt one segment and confirm the app opens with a gap, not a crash.

Platform:

- `cargo test --workspace` on Linux.
- `cargo check --target x86_64-pc-windows-gnu` and
  `--target aarch64-apple-darwin`.
- Runtime history read and write on macOS, including the Application Support
  path.
- Screenshot test for the scrubber and the look-back strip at 960x1040 and
  640x520.

## 17. Rollout

1. **Phase 1:** store, writer thread, retention, usage panel. No UI change
   beyond Settings. Record for one week on the reference hosts and verify
   size and query times.
2. **Phase 2:** since-you-last-looked strip and gap bands. This is the
   user-visible payoff and the smallest UI change.
3. **Phase 3:** timeline scrubber with presets.
4. **Phase 4:** agent bridge ring and `get_history` backfill.
5. **Phase 5:** disk forecast, daily line, incident bundle export.

Each phase is independently shippable. Phase 4 is not a dependency for
Phases 1 to 3.

## 18. Acceptance

1. A client left open for 24 hours produces 15 s and 60 s tiers within the
   size budget and queries 24 hours in under 10 ms.
2. Closing the client for 30 minutes and reopening shows a gap band and a
   since-last-look summary with no invented points.
3. Dragging the scrubber across 7 days shows the same values at the live edge
   as the live graphs.
4. A clock jump and an agent reboot each produce a visible boundary and no
   interpolation.
5. The per-host cap evicts oldest first and leaves the live view working.
6. A corrupt segment opens with a gap and a log line, not a crash or a
   deletion.
7. No generated file contains a token, source URL or command line.
8. Windows and macOS builds compile; macOS runtime read and write verified.
9. Existing tests stay green, including the hostile-name and cache-repeat
   tests.

## 19. Open questions

- Should 15 s retention default to 7 days or 14 days? Start at 7, measure.
- Should the agent ring be on by default for existing installs, or opt-in
  for one release? Recommendation: on, because it is under 1 MB and
  aggregate-only, but announce it in the release notes.
- Do we need per-process history for the selected PID beyond the live
  window? Defer until the scrubber exists and users ask.
- Is a 30-day default too long for a laptop? The usage panel and one-click
  clear make it defensible; revisit after the first month of real data.
