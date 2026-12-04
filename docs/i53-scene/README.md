# Issue 53 — the workload-investigation scene

One synthetic Linux host, two named workloads, one identifiable CPU consumer,
and one click: **Workloads → the filtered process table**. The host is paired
**read-only**, so the scene also shows what a read-only token can and cannot do.

This directory is the whole evidence bundle. Nothing here needs a live agent, a
network address, or a token — the fixture is a JSON file, and the pictures are
rendered from it by the crate's own tests.

Every name in it is **fictional**: the host is `harbor-01`, the user is
`svc-ops`, the address is documentation-range `192.0.2.10`, and the workloads
are `atlas-db` / `atlas-search`. No real host, user, image or address appears in
the JSON or in the screenshots, so the bundle can be attached to an issue as-is.

## What to look at

| file | what it is |
|---|---|
| `scenario.json` | the host, the processes, the pairing, and the **claimed** answer |
| `i53-1366x768-1-before-click.png` | both workloads on screen, the busy one marked |
| `i53-1366x768-2-after-click.png` | after one click: filtered to `atlas-db`, culprit named |
| `i53-1366x768-3-read-only.png` | the same selection under a read-only token |
| `i53-observed.json` | what the *render* showed, written by the screenshot test |

## The answer (derive it, do not trust it)

The scene asks one question: **the machine is at 79.6 % CPU — which process?**

Reading `scenario.json` yourself:

1. Total `cpu_pct` across `processes` is **79.6**, which is the machine figure.
2. Group by the cgroup boundary (`view::workload_key`): `atlas-db.service` has
   **3** pids and **76.2 %**, `atlas-search.service` **3** pids / **3.2 %**,
   `init.scope` **1** pid / **0.2 %**. The spike is `atlas-db`.
3. Inside `atlas-db.service` the rows are `pg-vacuum` (**71.4 %**), `postgres`
   (4.2 %), `conmon` (0.6 %). The consumer is **pid 2730, `pg-vacuum`**.

That is the claim in `expected`. The test does not read `expected` to decide;
it re-derives the answer from `processes` and only then compares, so editing
the fixture without redoing the arithmetic makes the test fail rather than
quietly move the goalposts.

## Repeat it

The click is a normal test — headless, no GPU, no window. Name the binary with
`--bin` and the test with its full path: `ebbtop-gui` has one binary and a bare
name filter that matches nothing prints `running 0 tests` and still exits 0, so
a command that never ran its test reads as a pass.

```bash
cargo test -p ebbtop-gui --bin ebbtop -- \
  app::tests::i53::i53_click_from_workloads_filters_to_the_culprit --exact
```

Require a match, not just a zero exit — the line has to say `1 passed`:

```bash
cargo test -p ebbtop-gui --bin ebbtop -- \
  app::tests::i53::i53_click_from_workloads_filters_to_the_culprit --exact \
  | grep -qE '^test result: ok\. 1 passed'
```

It drives the real path: `Event::Metrics` / `Event::Processes` as the client
thread delivers them, the real `App::draw`, and a real pointer click on the
workload row's own painted text rect. It asserts the filter took, the table
reads `3 of 7`, every surviving row belongs to the clicked boundary, the
culprit is present at the rendered share, and the quiet workload's
`search-api` is gone.

The pictures are a separate, ignored producer step (they need a wgpu adapter):

```bash
EBBTOP_SHOT_DIR=$PWD/docs/i53-scene \
  cargo test -p ebbtop-gui --bin ebbtop -- \
    app::tests::i53::i53_screenshots --exact --ignored
```

and the same matched-count requirement:

```bash
EBBTOP_SHOT_DIR=$PWD/docs/i53-scene \
  cargo test -p ebbtop-gui --bin ebbtop -- \
    app::tests::i53::i53_screenshots --exact --ignored \
  | grep -qE '^test result: ok\. 1 passed'
```

That rewrites all three PNGs and `i53-observed.json`. The annotations are
painted from the rects the app itself drew, in the app's own fonts, so a layout
change moves the markers instead of leaving them pointing at stale pixels.

## Why the pairing is read-only

`pairing.scope` is `read_only`, and the scene is built so that consequence is
visible rather than asserted:

- no `get_process_metrics` is ever sent, so the detail pane says
  *"detail unavailable for a read-only paired token"* instead of rendering an
  empty inspector (shot 3);
- `kill_gate` returns `KillReadOnly` before any row-level rule, and
  `queue_kill` sends nothing on the wire.

A reviewer can confirm both from shot 3 and from
`read_only_session_explains_the_detail_pane` / `kill_gate_names_read_only_first`
in `crates/ebbtop-gui/src/app.rs`.

## Consistency the fixture guarantees

Asserted in `i53.rs`, not assumed:

- process CPU shares sum to the machine total (±0.05);
- `host.cores` is 4 and `cpu_model` names a 4-core part, so the four per-core
  bars belong to the machine they are drawn on (`assert_core_model_coherence`);
- `per_core_jitter` has one entry per core and sums to zero, so the per-core
  bars mean the machine figure;
- each workload's pid count, CPU and memory equal the sum of its own rows;
- `hidden_process` belongs to the *other* workload (so "it disappeared" means
  the filter worked, not that the row was never there);
- the fixture's own identities are fictional, checked against the machine it is
  built on: the pairing source is the frame's host, the address is a
  documentation range (RFC 5737), the host is not the hostname of the machine
  running the test, and no row is owned by the account running it
  (`assert_fixture_identities_are_fictional`);
- the painted frame carries only identities `scenario.json` declares — every
  identity-shaped token it draws (host, user, pid, workload, image) is checked
  positively against the fixture's own values
  (`assert_paints_only_fixture_identities`). The check names no value to avoid:
  a list of forbidden identifiers would have to spell them, and this bundle is
  meant to be attached to an issue as-is.

## What this scene found

Writing it surfaced a real defect: both tables sense the row click, but each
cell drew a default (selectable) `Label`, which is itself a click widget laid
out **on top of** the row. Clicking a workload's **name** — what a user
actually aims at — did nothing; only blank space in the row filtered. The
process table had the same bug on its name cell.

Fixed by making the table cells' labels non-selectable so the row receives the
click, and pinned by `a_click_on_the_name_filters_the_table`.

## Scope

This is the third checklist item of issue 53. The positioning brief and the
labelled competitor comparison are separate items and are not in this bundle.
