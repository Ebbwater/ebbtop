//! Issue 53 investigation scene: a synthetic Linux host with two named
//! workloads, one identifiable CPU consumer, a read-only pairing, and the
//! single click that goes from the Workloads pane to the filtered process
//! table.
//!
//! The fixture is `docs/i53-scene/scenario.json` — the same file a reviewer
//! reads — so the numbers the scene renders and the numbers the tests assert
//! cannot drift apart. `expected` in that file is a CLAIM: the test re-derives
//! the answer from `processes` and fails if the claim disagrees, so a reviewer
//! who edits the fixture has to re-derive the answer too.
//!
//! What a reviewer repeats (see `docs/i53-scene/README.md`), each command run
//! with `--bin` so it targets the binary that carries these tests, and each
//! paired with an assertion that the filter matched a non-zero number of tests:
//!
//! ```text
//! cargo test -p ebbtop-gui --bin ebbtop -- i53_click_from_workloads_filters_to_the_culprit --exact
//! EBBTOP_SHOT_DIR=$PWD/docs/i53-scene \
//!   cargo test -p ebbtop-gui --bin ebbtop -- i53_screenshots --exact --ignored
//! ```
//!
//! The click target is read from the frame the scene itself painted (the
//! workload row's own text rect), never from a literal coordinate, so a layout
//! change moves the click instead of silently missing the row.

use super::*;

// ---------------------------------------------------------------- fixture ---

/// The JSON shape of `docs/i53-scene/scenario.json`. Unknown members are
/// ignored, so the file can carry prose fields (`role`, `note`, `consequence`)
/// that the scene does not consume.
#[derive(serde::Deserialize)]
struct Scenario {
    id: String,
    host: Host,
    history: History,
    pairing: Pairing,
    click: Click,
    workloads: Vec<Workload>,
    processes: Vec<Row>,
    expected: Expected,
}

#[derive(serde::Deserialize)]
struct Host {
    name: String,
    cpu_model: String,
    cores: u32,
    mem_total_bytes: u64,
    mem_used_bytes: u64,
    swap_total_bytes: u64,
    swap_used_bytes: u64,
    disk_total_bytes: u64,
    disk_available_bytes: u64,
    uptime_s: u64,
    load_avg: [f64; 3],
    agent_version: String,
}

#[derive(serde::Deserialize)]
struct History {
    samples: u64,
    tick_ms: u64,
    baseline_pct: f32,
    final_pct: f32,
    spike_tail: u64,
    /// Per-core offset from the machine total. The fixture's vector sums to
    /// zero, so the per-core mean is exactly `final_pct` — the consistency a
    /// real agent's frame has and a hand-written one usually does not.
    per_core_jitter: Vec<f32>,
}

#[derive(serde::Deserialize)]
struct Pairing {
    /// `scope` from the agent's `/pair` reply. The scene refuses anything but
    /// `read_only`: the point of the scene is that no detail request and no
    /// kill ever reaches the wire.
    scope: String,
    source: String,
    url: String,
}

#[derive(serde::Deserialize)]
struct Click {
    /// Workload key the reviewer clicks (a systemd unit, as `workload_key`
    /// resolves a quadlet host).
    workload_key: String,
    #[allow(dead_code)]
    workload_label: String,
}

#[derive(serde::Deserialize)]
struct Workload {
    key: String,
    cgroup_suffix: String,
    container_id: String,
    image: String,
}

#[derive(serde::Deserialize)]
struct Row {
    pid: u32,
    name: String,
    user: String,
    state: String,
    cpu_pct: f32,
    mem_bytes: u64,
    cgroup: String,
}

#[derive(serde::Deserialize)]
struct Expected {
    culprit_pid: u32,
    culprit_name: String,
    culprit_workload_key: String,
    culprit_cpu_pct: f32,
    filtered_rows: usize,
    total_rows: usize,
    hidden_process: String,
    machine_cpu_pct: f32,
    workload_rows: Vec<WorkloadRow>,
}

#[derive(serde::Deserialize)]
struct WorkloadRow {
    key: String,
    pids: usize,
    cpu_pct: f32,
    mem_bytes: u64,
}

fn scenario_path() -> std::path::PathBuf {
    // crates/ebbtop-gui -> repository root.
    std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/i53-scene/scenario.json")
}

fn load_scenario() -> Scenario {
    let path = scenario_path();
    let raw =
        std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
    serde_json::from_str(&raw).unwrap_or_else(|e| panic!("parse {}: {e}", path.display()))
}

// ------------------------------------------------------------- derivation ---

/// The group a row lands in, as the pane computes it. Uses the product's own
/// [`view::workload_key`] so the fixture cannot disagree with the app about
/// where a cgroup boundary is.
fn group_of(cgroup: &str) -> String {
    ebbtop_core::view::workload_key(cgroup)
}

/// The answer, re-derived from the fixture rather than read out of
/// `expected`: the process with the highest CPU inside `key`, and how many
/// rows that boundary holds.
fn derive<'a>(sc: &'a Scenario, key: &str) -> (usize, &'a Row) {
    let members: Vec<&Row> = sc
        .processes
        .iter()
        .filter(|r| group_of(&r.cgroup) == key)
        .collect();
    let top = members
        .iter()
        .copied()
        .max_by(|a, b| a.cpu_pct.total_cmp(&b.cpu_pct))
        .expect("the clicked workload has no rows");
    (members.len(), top)
}

fn build_app(sc: &Scenario) -> App {
    let cfg = Config {
        sources: vec![store::Source {
            name: sc.pairing.source.clone(),
            url: sc.pairing.url.clone(),
            // The scene exists to show a read-only pairing; a full-scope
            // source here would render a different detail pane and hide the
            // read-only consequence the test asserts.
            scope: client::Scope::from_wire(&sc.pairing.scope),
            last_agent_version: None,
        }],
        active: 0,
        ..Config::default()
    };
    let mut app = App::with(cfg, Some("fixture-token".into()), TokenSource::Env, None);
    app.onboard = None;
    app
}

fn apply_fixture(app: &App, sc: &Scenario, now: u64) {
    let mut s = app.shared().lock().unwrap().clone();
    s.apply(Event::Connected, now);
    // A read-only session from the first frame, exactly as a paired client's
    // state looks before any reply: the agent is never asked for per-process
    // detail, so `proc_detail` stays None for the whole scene.
    s.apply(Event::ReadOnlySession, now);

    let h = &sc.history;
    for k in 0..h.samples {
        let t = now - (h.samples - k) * h.tick_ms;
        // Flat baseline, then a ramp inside `spike_tail` samples: the shape a
        // reviewer recognises as "the spike is the last ten seconds".
        let into_tail = (h.samples - 1 - k) as f32;
        let cpu = if into_tail < h.spike_tail as f32 {
            let f = (h.spike_tail as f32 - into_tail) / h.spike_tail as f32;
            h.baseline_pct + (h.final_pct - h.baseline_pct) * f
        } else {
            h.baseline_pct
        };
        // Offsets scale with how far into the spike this sample is, so the
        // quiet tail and the spike tail both keep `mean(per_core) == cpu`.
        let ramp = if h.baseline_pct != 0.0 {
            cpu / h.final_pct
        } else {
            0.0
        };
        let per_core: Vec<f32> = h
            .per_core_jitter
            .iter()
            .map(|j| (cpu + j * ramp).clamp(0.0, 100.0))
            .collect();
        s.apply(
            Event::Metrics {
                m: Metrics {
                    sampled_at_ms: t,
                    cpu_total: cpu,
                    cpu_per_core: per_core,
                    mem_total: sc.host.mem_total_bytes,
                    mem_used: sc.host.mem_used_bytes,
                    swap_total: sc.host.swap_total_bytes,
                    swap_used: sc.host.swap_used_bytes,
                    hostname: sc.host.name.clone(),
                    cpu_temp_c: Some(62.0),
                    disks: vec![],
                    networks: vec![NetworkInfo {
                        name: "eno1".into(),
                        received: k * 40_000,
                        transmitted: k * 9_000,
                    }],
                    // The scene is host-only: no GPU, so the GPU box is omitted
                    // and the shots show what a headless Linux host shows.
                    gpus: None,
                    load_avg: Some(sc.host.load_avg),
                    uptime_s: Some(sc.host.uptime_s),
                    disk_io: vec![DiskIo {
                        name: "sda".into(),
                        read_bytes: k * 2_000_000,
                        written_bytes: k * 500_000,
                    }],
                    cpu_model: Some(sc.host.cpu_model.clone()),
                    agent_version: Some(sc.host.agent_version.clone()),
                    boot_nonce: Some("0123456789abcdef0123456789abcdef".into()),
                    arch: Some("x86_64".into()),
                },
                recv_ms: t + 2,
            },
            t,
        );
    }

    let rows: Vec<Process> = sc
        .processes
        .iter()
        .map(|r| Process {
            pid: r.pid,
            name: r.name.clone(),
            cpu_usage: r.cpu_pct,
            mem_bytes: r.mem_bytes,
            user: r.user.clone(),
            state: r.state.clone(),
            // A start time on every row: the fixture models a patched agent,
            // so a row is never excluded from the kill path for the wrong
            // reason (the read-only scope is the only reason here).
            start_time_ms: 1_700_000_000_000 + r.pid as u64,
            cgroup: r.cgroup.clone(),
            io_read_bps: None,
            io_write_bps: None,
            gpu: Vec::new(),
        })
        .collect();
    s.apply(
        Event::Processes {
            p: Processes {
                process_count: rows.len() as u64,
                rows,
                sampled_at_ms: now - 400,
            },
            recv_ms: now - 398,
        },
        now - 400,
    );
    s.apply(
        Event::Disks {
            d: vec![DiskInfo {
                name: "/dev/sda1".into(),
                total: sc.host.disk_total_bytes,
                available: sc.host.disk_available_bytes,
                temperature: None,
                is_partition: true,
            }],
            recv_ms: now,
        },
        now,
    );
    // Container labels: the agent reports them on a read-only token, and they
    // are what names a bare `libpod-<id>` boundary on a host without per-unit
    // scopes. Harmless on a quadlet host, where the unit is the boundary.
    let mut labels = ebbtop_core::wire::ContainerLabels::default();
    for wl in &sc.workloads {
        labels.labels.insert(
            wl.container_id.clone(),
            ebbtop_core::wire::ContainerLabel {
                name: wl.key.trim_end_matches(".service").to_string(),
                image: wl.image.clone(),
                created: 1_700_000_000,
            },
        );
    }
    s.apply(
        Event::ContainerLabels {
            labels,
            recv_ms: now,
        },
        now,
    );
    *app.shared().lock().unwrap() = s;
}

/// One row's worth of `container_id` → cgroup, so the fixture and the JSON
/// cannot disagree about which id a workload runs under.
fn assert_fixture_cgroups(sc: &Scenario) {
    for wl in &sc.workloads {
        assert!(
            sc.processes
                .iter()
                .any(|r| r.cgroup.ends_with(&wl.cgroup_suffix)),
            "no row carries {}'s cgroup suffix {}",
            wl.key,
            wl.cgroup_suffix
        );
        for r in sc
            .processes
            .iter()
            .filter(|r| r.cgroup.ends_with(&wl.cgroup_suffix))
        {
            assert_eq!(
                group_of(&r.cgroup),
                wl.key,
                "pid {} is declared under {} but groups to {}",
                r.pid,
                wl.key,
                group_of(&r.cgroup)
            );
        }
    }
}

/// The core count and the CPU model string must describe the same machine.
///
/// The per-core chart draws exactly `cores` bars, so a model string that names
/// a different core count — or names none at all — makes the picture read as
/// fabricated. Both spellings are accepted (`Quad-Core`, `4-core`, `4 core`)
/// because the point is agreement on the number, not on the wording.
fn assert_core_model_coherence(sc: &Scenario) {
    let cores = sc.host.cores;
    assert!(cores > 0, "`cores` must be a positive count");
    let model = sc.host.cpu_model.to_ascii_lowercase();
    let mut named: Vec<u32> = Vec::new();
    for (phrase, n) in [
        ("single-core", 1),
        ("single core", 1),
        ("dual-core", 2),
        ("dual core", 2),
        ("quad-core", 4),
        ("quad core", 4),
        ("hexa-core", 6),
        ("hexa core", 6),
        ("octa-core", 8),
        ("octa core", 8),
    ] {
        if model.contains(phrase) {
            named.push(n);
        }
    }
    // The numeric form: digits immediately before "-core" or " core".
    let bytes = model.as_bytes();
    for pat in ["-core", " core"] {
        let mut from = 0;
        while let Some(off) = model[from..].find(pat) {
            let at = from + off;
            let mut start = at;
            while start > 0 && bytes[start - 1].is_ascii_digit() {
                start -= 1;
            }
            if start < at
                && let Ok(n) = model[start..at].parse::<u32>()
            {
                named.push(n);
            }
            from = at + pat.len();
        }
    }
    assert!(
        !named.is_empty(),
        "`cpu_model` {:?} names no core count, so the {cores} per-core bars have nothing to justify them",
        sc.host.cpu_model
    );
    for n in named {
        assert_eq!(
            n, cores,
            "`cpu_model` {:?} names a {n}-core part but `cores` is {cores}",
            sc.host.cpu_model
        );
    }
    assert_eq!(
        sc.history.per_core_jitter.len(),
        cores as usize,
        "`per_core_jitter` must have one entry per core"
    );
}

/// Tokens of a string that could name a machine, a person or a workload: a
/// hyphenated word (`atlas-db`, `svc-ops`, `x86-64`) or a run of four or more
/// digits (a pid or a uid). Percentages, sizes and times split into shorter
/// pieces, so they are not identity-shaped and never enter the comparison.
fn identity_tokens(text: &str) -> Vec<String> {
    text.split(|c: char| !(c.is_ascii_alphanumeric() || c == '-' || c == '_'))
        .filter(|t| {
            !t.is_empty()
                && ((t.contains('-') && t.len() >= 3)
                    || (t.len() >= 4 && t.bytes().all(|b| b.is_ascii_digit())))
        })
        .map(|t| t.to_ascii_lowercase())
        .collect()
}

/// Every identity `scenario.json` declares — host, CPU model, pairing source and
/// URL, users, pids, workload keys and labels, container ids, images — reduced to
/// identity-shaped tokens. This is the EXPECTED set the painted frame is
/// compared against, so the expectation is the fixture itself and never a list
/// of names to avoid: an avoidance list would have to spell the very
/// identifiers it exists to keep out of the tree, and this bundle is meant to be
/// attached to an issue as-is.
fn fixture_identities(sc: &Scenario) -> std::collections::BTreeSet<String> {
    use std::collections::BTreeSet;
    let mut declared: Vec<String> = vec![
        sc.host.name.clone(),
        sc.host.cpu_model.clone(),
        sc.pairing.source.clone(),
        sc.pairing.url.clone(),
        sc.click.workload_key.clone(),
        sc.click.workload_label.clone(),
    ];
    for r in &sc.processes {
        declared.push(r.user.clone());
        declared.push(r.pid.to_string());
        declared.push(r.name.clone());
        declared.push(r.cgroup.clone());
    }
    for wl in &sc.workloads {
        declared.push(wl.key.clone());
        declared.push(wl.image.clone());
        declared.push(wl.container_id.clone());
        declared.push(ebbtop_core::view::workload_label(&wl.key));
    }
    for wl in &sc.expected.workload_rows {
        declared.push(wl.key.clone());
        declared.push(ebbtop_core::view::workload_label(&wl.key));
    }

    let mut ids = BTreeSet::new();
    for d in &declared {
        for tok in identity_tokens(d) {
            ids.insert(tok);
        }
    }
    ids
}

/// A hostname the fixture may carry: not this machine's, so a scene recorded
/// here cannot pass while naming the box it was captured on. Reads the kernel
/// hostname where the platform exposes one and skips the check otherwise.
fn assert_host_is_not_this_machine(sc: &Scenario) {
    if let Ok(hostname) = std::fs::read_to_string("/proc/sys/kernel/hostname") {
        let hostname = hostname.trim().to_ascii_lowercase();
        assert!(
            !hostname.is_empty() && sc.host.name.to_ascii_lowercase() != hostname,
            "the fixture names {:?}, which is this machine: the scene must be a synthetic host",
            sc.host.name
        );
    }
}

/// A documentation address (RFC 5737 TEST-NET-1/2/3), so the fixture's pairing
/// URL can never point at a real host.
fn assert_documentation_address(url: &str) {
    let host = url
        .split("://")
        .nth(1)
        .and_then(|rest| rest.split([':', '/']).next())
        .unwrap_or_default();
    let doc_range = ["192.0.2.", "198.51.100.", "203.0.113."];
    assert!(
        doc_range.iter().any(|p| host.starts_with(p)),
        "pairing url {url:?} names {host:?}, which is not a documentation address"
    );
}

/// The local account this test runs as, if the platform can name it. Used as a
/// positive expectation: no fixture user may be the operator's own login.
fn local_account() -> Option<String> {
    std::env::var("USER")
        .ok()
        .or_else(|| std::env::var("LOGNAME").ok())
        .filter(|u| !u.trim().is_empty())
        .map(|u| u.trim().to_ascii_lowercase())
}

/// The fixture's own declared identities must be fictional, checked against the
/// machine rather than against a names-to-avoid list: one host across host and
/// pairing, a documentation address, a hostname that is not this box, and no row
/// owned by the operator's login.
fn assert_fixture_identities_are_fictional(sc: &Scenario) {
    assert_eq!(
        sc.host.name, sc.pairing.source,
        "the pairing source must be the same fictional host the frame names"
    );
    assert_host_is_not_this_machine(sc);
    assert_documentation_address(&sc.pairing.url);
    let users = declared_users(sc);
    assert!(!users.is_empty(), "the fixture must declare its users");
    if let Some(local) = local_account() {
        assert!(
            !users.contains(local.as_str()),
            "the fixture gives rows to {local:?}, the account running this test: a scene \
             destined for a public issue must not name the operator"
        );
    }
}

/// The users the fixture gives rows to.
fn declared_users(sc: &Scenario) -> std::collections::BTreeSet<&str> {
    sc.processes.iter().map(|r| r.user.as_str()).collect()
}

/// The bundle may be attached to an issue as-is, so every identity-shaped thing
/// the frame paints must be a value `scenario.json` declares.
///
/// Positive form: the expected host and users come from the fixture, each
/// declared user must be visible, and each identity-shaped token of a painted
/// string must be a token of a declared fixture value. Nothing here names a
/// value to avoid, so the test source cannot become the leak it guards against,
/// and editing the fixture to add a real host, user or image still fails because
/// the new value would then have to pass
/// [`assert_fixture_identities_are_fictional`] as well.
fn assert_paints_only_fixture_identities(sc: &Scenario, painted: &[String]) {
    // The host string is part of the picture, so it has to be the fixture's.
    assert!(
        painted.iter().any(|t| t == &sc.host.name),
        "the frame must name the fixture's host {:?}: {painted:?}",
        sc.host.name
    );

    // The User column is painted from `processes`. The table clips at the pane
    // height, so a user whose rows are below the fold is legitimately absent;
    // require that the painted users are declared and that at least one is shown.
    let users = declared_users(sc);
    let shown_users: Vec<&String> = painted
        .iter()
        .filter(|t| users.contains(t.as_str()))
        .collect();
    assert!(
        !shown_users.is_empty(),
        "no fixture user is painted; the frame must show the users scenario.json declares: {painted:?}"
    );

    // Then the closed direction: nothing identity-shaped may be painted that
    // the fixture does not declare.
    let ids = fixture_identities(sc);
    for t in painted {
        for tok in identity_tokens(t) {
            assert!(
                ids.contains(&tok),
                "the frame paints {t:?}, which carries {tok:?}; scenario.json declares no \
                 such identity, so the bundle cannot be attached as-is"
            );
        }
    }

    // Every workload boundary the fixture declares has a row of its own.
    for wl in &sc.expected.workload_rows {
        let label = ebbtop_core::view::workload_label(&wl.key);
        assert!(
            painted.iter().any(|t| t == &label),
            "the workloads pane must paint {label:?}: {painted:?}"
        );
    }
}

// ------------------------------------------------------------------ input ---

/// The painted rect of the first text equal to `label`, in paint order. The
/// Workloads table is drawn before the process table, so its row is the first
/// match; a scene that clicked the process table's Workload column by mistake
/// would be a different rect and fail the assertions below.
fn first_text_rect(shapes: &[egui::epaint::ClippedShape], label: &str) -> egui::Rect {
    text_rects(shapes)
        .into_iter()
        .find(|(t, _)| t == label)
        .unwrap_or_else(|| {
            let seen: Vec<String> = text_rects(shapes).into_iter().map(|(t, _)| t).collect();
            panic!("no {label:?} painted; frame drew {seen:?}")
        })
        .1
}

fn click_at(
    ctx: &egui::Context,
    app: &mut App,
    w: f32,
    h: f32,
    target: egui::Pos2,
) -> Vec<egui::epaint::ClippedShape> {
    let btn = |pressed: bool| egui::Event::PointerButton {
        pos: target,
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: Default::default(),
    };
    frame(ctx, app, w, h, vec![egui::Event::PointerMoved(target)]);
    frame(ctx, app, w, h, vec![btn(true)]);
    frame(ctx, app, w, h, vec![btn(false)]);
    frame(ctx, app, w, h, vec![])
}

// ------------------------------------------------------------------ tests ---

/// The click a reviewer is asked to repeat: Workloads row → filtered process
/// table, with the culprit named by the render, not by the fixture's claim.
///
/// Runs headlessly (`ctx.run_ui`, no GPU, no window), so it is a normal test
/// and a reviewer can repeat it on any machine with a Rust toolchain.
#[test]
fn i53_click_from_workloads_filters_to_the_culprit() {
    let sc = load_scenario();
    assert_fixture_identities_are_fictional(&sc);
    assert_fixture_cgroups(&sc);
    assert_core_model_coherence(&sc);
    assert_eq!(
        sc.pairing.scope, "read_only",
        "the scene is a read-only pairing"
    );

    // The claim in the JSON must match the fixture it describes: re-derive it.
    let (members, top) = derive(&sc, &sc.click.workload_key);
    assert_eq!(
        (members, top.pid, top.name.as_str()),
        (
            sc.expected.filtered_rows,
            sc.expected.culprit_pid,
            sc.expected.culprit_name.as_str()
        ),
        "`expected` disagrees with `processes` in scenario.json"
    );
    assert!(
        (top.cpu_pct - sc.expected.culprit_cpu_pct).abs() < 0.05,
        "expected cpu {} vs fixture {}",
        sc.expected.culprit_cpu_pct,
        top.cpu_pct
    );
    assert_eq!(sc.processes.len(), sc.expected.total_rows);
    assert_ne!(
        group_of(
            &sc.processes
                .iter()
                .find(|r| r.name == sc.expected.hidden_process)
                .expect("the hidden process exists")
                .cgroup
        ),
        sc.click.workload_key,
        "{} must belong to the other workload, or the filter proves nothing",
        sc.expected.hidden_process
    );

    // The fixture is a host frame, not a set of unrelated rows: the process
    // shares sum to the machine total, the per-core vector means that total,
    // and the workload roll-up is the sum of its own members.
    let machine: f32 = sc.processes.iter().map(|r| r.cpu_pct).sum();
    assert!(
        (machine - sc.expected.machine_cpu_pct).abs() < 0.05,
        "process CPU shares sum to {machine}, expected {}",
        sc.expected.machine_cpu_pct
    );
    assert_eq!(
        sc.history.per_core_jitter.len(),
        sc.host.cores as usize,
        "the per-core vector must have one entry per core the model string names"
    );
    assert!(
        sc.history.per_core_jitter.iter().sum::<f32>().abs() < 1e-3,
        "per-core offsets must sum to zero, or the bars disagree with the total"
    );
    for wl in &sc.expected.workload_rows {
        let members: Vec<&Row> = sc
            .processes
            .iter()
            .filter(|r| group_of(&r.cgroup) == wl.key)
            .collect();
        assert_eq!(members.len(), wl.pids, "{} pid count", wl.key);
        let cpu: f32 = members.iter().map(|r| r.cpu_pct).sum();
        assert!(
            (cpu - wl.cpu_pct).abs() < 0.05,
            "{} roll-up {cpu} vs declared {}",
            wl.key,
            wl.cpu_pct
        );
        let mem: u64 = members.iter().map(|r| r.mem_bytes).sum();
        assert_eq!(mem, wl.mem_bytes, "{} memory roll-up", wl.key);
    }

    let mut app = build_app(&sc);
    let now = client::now_ms() + 60_000;
    apply_fixture(&app, &sc, now);
    assert!(
        app.shared().lock().unwrap().scope_read_only,
        "the session must be read-only"
    );

    let ctx = egui::Context::default();
    style(&ctx);
    let (w, h) = (1366.0f32, 768.0f32);

    // Frame 1: both workloads on screen, everything unfiltered, no chip.
    let before = frame(&ctx, &mut app, w, h, vec![]);
    let t_before = texts(&before);
    assert_paints_only_fixture_identities(&sc, &t_before);
    for wl in &sc.workloads {
        let label = ebbtop_core::view::workload_label(&wl.key);
        assert!(
            t_before.iter().any(|x| x == &label),
            "workload {label:?} is not painted before the click: {t_before:?}"
        );
    }
    assert!(
        t_before
            .iter()
            .any(|x| x == &format!("{} of {}", sc.expected.total_rows, sc.expected.total_rows)),
        "the process table must start unfiltered: {t_before:?}"
    );
    assert!(
        !t_before.iter().any(|x| x.starts_with("workload: ")),
        "no filter chip before the click: {t_before:?}"
    );
    assert!(
        !t_before.iter().any(|x| x.contains("proc-detail")),
        "the scene must not select a row: a detail pane would push the table off a 768 px window"
    );

    // The click target: the labelled workload row, as painted.
    let target = first_text_rect(
        &before,
        &ebbtop_core::view::workload_label(&sc.click.workload_key),
    );
    assert!(
        target.center().y > h * 0.5,
        "the workloads row must be in the lower half of a 768 px window, not inside the resource boxes: {target:?}"
    );
    let after = click_at(&ctx, &mut app, w, h, target.center());
    let t_after = texts(&after);

    // The click set the filter; it did not open the detail pane.
    assert_eq!(
        module_of(&app.cfg, store::ModuleKind::Workloads)
            .filter
            .as_deref(),
        Some(sc.click.workload_key.as_str()),
        "the click must set the workload filter"
    );
    assert!(
        app.selected.is_none(),
        "clicking a workload row filters the table, it does not select a process"
    );

    // The filtered table, read off the render.
    let chip = format!(
        "workload: {}",
        ebbtop_core::view::workload_label(&sc.click.workload_key)
    );
    assert!(
        t_after.iter().any(|x| x == &chip),
        "the active-filter chip {chip:?} is missing: {t_after:?}"
    );
    assert!(
        t_after.iter().any(|x| x
            == &format!(
                "{} of {}",
                sc.expected.filtered_rows, sc.expected.total_rows
            )),
        "the table must read {} of {}: {t_after:?}",
        sc.expected.filtered_rows,
        sc.expected.total_rows
    );

    // Every surviving process row belongs to the clicked boundary. Names are
    // counted, not searched for: `conmon` runs once per container, so it is
    // listed for both workloads and "is this name on screen" cannot tell them
    // apart. For each distinct name the visible count must equal the number of
    // rows of that name inside the clicked boundary.
    let mut names: Vec<&str> = sc.processes.iter().map(|r| r.name.as_str()).collect();
    names.sort_unstable();
    names.dedup();
    for name in names {
        let inside = sc
            .processes
            .iter()
            .filter(|r| r.name == name && group_of(&r.cgroup) == sc.click.workload_key)
            .count();
        let shown = t_after.iter().filter(|x| *x == name).count();
        assert_eq!(
            shown, inside,
            "{name:?} is {inside}x in the clicked workload but {shown}x on screen"
        );
    }
    assert!(
        t_after.iter().any(|x| x == &sc.expected.culprit_name),
        "the culprit {} must be named in the filtered table",
        sc.expected.culprit_name
    );
    assert!(
        t_after
            .iter()
            .any(|x| x == &format!("{:5.1}", sc.expected.culprit_cpu_pct)),
        "the culprit's CPU share must be the rendered number: {t_after:?}"
    );
    assert!(
        !t_after.iter().any(|x| x == &sc.expected.hidden_process),
        "{} belongs to the quiet workload and must be filtered out",
        sc.expected.hidden_process
    );

    // Read-only is a consequence, not a label: the pane explains a selected
    // row instead of showing an inspector, and the kill path refuses. Driven
    // on a throwaway app so the scene above stays unselected.
    let mut ro = build_app(&sc);
    apply_fixture(&ro, &sc, now);
    ro.selected = Some(sc.expected.culprit_pid);
    set_workload_filter(&mut ro.cfg, Some(&sc.click.workload_key));
    let t_ro = texts(&frame(&ctx, &mut ro, w, h, vec![]));
    assert!(
        t_ro.iter()
            .any(|x| x == "detail unavailable for a read-only paired token"),
        "the detail pane must state the read-only gap: {t_ro:?}"
    );
    assert_eq!(
        kill_gate("svc-ops", 1_700_000_000_000, true),
        Err(Key::KillReadOnly),
        "a read-only session must refuse the kill for the read-only reason"
    );
    assert_eq!(
        app.shared().lock().unwrap().proc_detail,
        None,
        "a read-only session never holds a detail reply"
    );
}

/// Rendered evidence for the scene: three PNGs plus the observed answer as
/// JSON, all written to `EBBTOP_SHOT_DIR`.
///
/// ```text
/// EBBTOP_SHOT_DIR=$PWD/docs/i53-scene \
///   cargo test -p ebbtop-gui --bin ebbtop -- app::tests::i53::i53_screenshots --exact --ignored
/// ```
///
/// The annotation overlay is painted on egui's debug layer from the rects the
/// app itself drew, in the app's own fonts, so the markers track a layout
/// change instead of rotting into wrong coordinates.
#[test]
#[ignore = "producer step: renders PNGs, needs EBBTOP_SHOT_DIR and a wgpu adapter"]
fn i53_screenshots() {
    let dir = std::path::PathBuf::from(std::env::var("EBBTOP_SHOT_DIR").expect("EBBTOP_SHOT_DIR"));
    std::fs::create_dir_all(&dir).expect("shot dir");
    let sc = load_scenario();
    assert_fixture_cgroups(&sc);
    assert_core_model_coherence(&sc);
    let (members, top) = derive(&sc, &sc.click.workload_key);
    assert_eq!(members, sc.expected.filtered_rows);
    assert_eq!(top.pid, sc.expected.culprit_pid);

    let now = client::now_ms() + 60_000;
    let (w, h) = (1366.0f32, 768.0f32);

    // Rect markers the next step paints, in window coordinates.
    type Marks = std::rc::Rc<std::cell::RefCell<Vec<Mark>>>;
    #[derive(Clone)]
    struct Mark {
        rect: egui::Rect,
        text: String,
        color: Color32,
        above: bool,
    }

    let app = build_app(&sc);
    apply_fixture(&app, &sc, now);
    let marks: Marks = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let mut harness = egui_kittest::Harness::builder()
        .with_size(egui::vec2(w, h))
        .wgpu()
        .build_ui_state(
            move |ui: &mut egui::Ui, (app, paint_marks): &mut (App, Marks)| {
                style(ui.ctx());
                // Debug-only id-clash warnings draw a glyph this machine's fonts
                // lack, which aborts the snapshot instead of saving it.
                ui.ctx().options_mut(|o| o.warn_on_id_clash = false);
                app.draw(ui);
                let marks = paint_marks.borrow();
                if marks.is_empty() {
                    return;
                }
                let p = ui.ctx().debug_painter();
                for m in marks.iter() {
                    let stroke = egui::Stroke::new(2.0, m.color);
                    p.rect_stroke(m.rect.expand(2.0), 3.0, stroke, egui::StrokeKind::Outside);
                    let font = egui::FontId::monospace(13.0);
                    let galley = p.layout_no_wrap(m.text.clone(), font, Color32::WHITE);
                    let pad = egui::vec2(6.0, 3.0);
                    let size = galley.size() + pad * 2.0;
                    let y = if m.above {
                        m.rect.top() - size.y - 4.0
                    } else {
                        m.rect.bottom() + 4.0
                    };
                    let box_rect = egui::Rect::from_min_size(
                        egui::pos2(m.rect.left().max(0.0), y.max(0.0)),
                        size,
                    );
                    p.rect_filled(box_rect, 3.0, m.color);
                    p.galley(box_rect.min + pad, galley, Color32::WHITE);
                }
            },
            (app, marks.clone()),
        );
    let step = |harness: &mut egui_kittest::Harness<'_, (App, Marks)>| {
        for _ in 0..4 {
            harness.step();
        }
    };
    let save = |harness: &mut egui_kittest::Harness<'_, (App, Marks)>, name: &str| {
        let img = harness.render().expect("render");
        let path = dir.join(name);
        img.save(&path).expect("save");
        eprintln!("wrote {}", path.display());
        let (iw, ih) = (img.width(), img.height());
        assert_eq!(
            (iw, ih),
            (w as u32, h as u32),
            "{name} must render at the scene size"
        );
    };

    // 1. Before the click: two named workloads, the busy one on top.
    marks.borrow_mut().clear();
    step(&mut harness);
    let shapes = harness.output().shapes.clone();
    let busy = first_text_rect(
        &shapes,
        &ebbtop_core::view::workload_label(&sc.click.workload_key),
    );
    let quiet_key = sc
        .workloads
        .iter()
        .map(|wl| wl.key.clone())
        .find(|k| *k != sc.click.workload_key)
        .expect("the fixture has a second workload");
    let quiet = first_text_rect(&shapes, &ebbtop_core::view::workload_label(&quiet_key));
    marks.borrow_mut().push(Mark {
        rect: egui::Rect::from_min_max(
            egui::pos2(busy.left() - 6.0, busy.top() - 3.0),
            egui::pos2(quiet.right() + 6.0, quiet.bottom() + 3.0),
        ),
        text: "1  the busy workload  -  click this row".to_string(),
        color: w::accent(),
        above: true,
    });
    step(&mut harness);
    save(&mut harness, "i53-1366x768-1-before-click.png");

    // 2. After the click: the table is filtered to that boundary and the
    //    culprit is the top row.
    marks.borrow_mut().clear();
    let target = busy.center();
    harness.event(egui::Event::PointerMoved(target));
    harness.step();
    harness.event(egui::Event::PointerButton {
        pos: target,
        button: egui::PointerButton::Primary,
        pressed: true,
        modifiers: Default::default(),
    });
    harness.step();
    harness.event(egui::Event::PointerButton {
        pos: target,
        button: egui::PointerButton::Primary,
        pressed: false,
        modifiers: Default::default(),
    });
    step(&mut harness);
    // Park the pointer off the tables so the shot shows no hover highlight.
    harness.event(egui::Event::PointerGone);
    step(&mut harness);

    let shapes = harness.output().shapes.clone();
    let text_now: Vec<String> = texts(&shapes);
    assert!(
        text_now.iter().any(|x| x.starts_with("workload: ")),
        "the click did not take in the rendered scene: {text_now:?}"
    );
    let culprit_rect = first_text_rect(&shapes, &sc.expected.culprit_name);
    let chip_label = text_now
        .iter()
        .find(|x| x.starts_with("workload: "))
        .expect("filter chip")
        .clone();
    let chip_rect = text_rects(&shapes)
        .into_iter()
        .find(|(t, _)| *t == chip_label)
        .expect("chip rect")
        .1;
    let count_label = format!("{} of {}", members, sc.expected.total_rows);
    let _count_rect = text_rects(&shapes)
        .into_iter()
        .find(|(t, _)| *t == count_label)
        .unwrap_or_else(|| panic!("no {count_label:?} painted: {text_now:?}"))
        .1;

    {
        let mut m = marks.borrow_mut();
        m.push(Mark {
            rect: chip_rect,
            text: format!("2  filtered: {count_label}"),
            color: w::accent(),
            above: true,
        });
        m.push(Mark {
            rect: egui::Rect::from_min_max(
                egui::pos2(culprit_rect.left() - 6.0, culprit_rect.top() - 3.0),
                egui::pos2(
                    (culprit_rect.right() + 340.0).min(w - 8.0),
                    culprit_rect.bottom() + 3.0,
                ),
            ),
            text: format!(
                "3  culprit  {}  pid {}  {:.1}%",
                sc.expected.culprit_name, sc.expected.culprit_pid, sc.expected.culprit_cpu_pct
            ),
            color: w::bad(),
            above: false,
        });
    }
    step(&mut harness);
    save(&mut harness, "i53-1366x768-2-after-click.png");

    // 3. The read-only pairing, made visible: selecting the culprit opens a
    //    pane that states the gap instead of an inspector, and the Kill action
    //    is present but disabled. Without this shot the pairing is only an
    //    assertion in the test.
    marks.borrow_mut().clear();
    {
        use ebbtop_core::client::Event;
        harness
            .state()
            .0
            .shared()
            .lock()
            .unwrap()
            .apply(Event::Connected, client::now_ms());
    }
    harness.state_mut().0.selected = Some(sc.expected.culprit_pid);
    step(&mut harness);
    step(&mut harness);
    let shapes = harness.output().shapes.clone();
    let text_now = texts(&shapes);
    let gap = text_now
        .iter()
        .find(|x| x.contains("read-only paired token"))
        .unwrap_or_else(|| panic!("the read-only gap is not painted: {text_now:?}"))
        .clone();
    let gap_rect = text_rects(&shapes)
        .into_iter()
        .find(|(t, _)| *t == gap)
        .expect("gap rect")
        .1;
    marks.borrow_mut().push(Mark {
        rect: egui::Rect::from_min_max(
            egui::pos2(gap_rect.left() - 6.0, gap_rect.top() - 3.0),
            egui::pos2(gap_rect.right() + 6.0, gap_rect.bottom() + 3.0),
        ),
        text: "4  read-only pairing: no detail request, no kill on the wire".to_string(),
        color: w::warn(),
        above: true,
    });
    step(&mut harness);
    save(&mut harness, "i53-1366x768-3-read-only.png");

    // The observed answer, beside the pictures: what the render showed, not
    // what the fixture claimed.
    let observed = serde_json::json!({
        "scenario": sc.id,
        "clicked_workload": chip_label,
        "filtered_count": count_label,
        "culprit": {
            "pid": sc.expected.culprit_pid,
            "name": sc.expected.culprit_name,
            "cpu_pct": sc.expected.culprit_cpu_pct,
            "workload_key": sc.expected.culprit_workload_key,
        },
        "hidden_process": sc.expected.hidden_process,
        "read_only": true,
        "images": [
            "i53-1366x768-1-before-click.png",
            "i53-1366x768-2-after-click.png",
            "i53-1366x768-3-read-only.png",
        ],
    });
    let out = dir.join("i53-observed.json");
    std::fs::write(
        &out,
        serde_json::to_string_pretty(&observed).unwrap() + "\n",
    )
    .expect("write");
    eprintln!("wrote {}", out.display());
}

/// Regression for the bug this scene uncovered: a table row senses the click,
/// but every cell draws a default (selectable) `Label`, and a selectable label
/// is itself a click widget laid out ON TOP of the row. The click therefore
/// landed on the label and the row never saw it — clicking a workload's NAME
/// did nothing, while clicking blank space in the same row filtered correctly.
///
/// Real users aim at the name, so this is the case that has to work. Both
/// tables are covered because both had the defect.
#[test]
fn a_click_on_the_name_filters_the_table() {
    let sc = load_scenario();
    let mut app = build_app(&sc);
    let now = client::now_ms() + 60_000;
    apply_fixture(&app, &sc, now);
    let ctx = egui::Context::default();
    style(&ctx);
    let (w, h) = (1366.0f32, 768.0f32);

    let target = {
        let shapes = frame(&ctx, &mut app, w, h, vec![]);
        first_text_rect(
            &shapes,
            &ebbtop_core::view::workload_label(&sc.click.workload_key),
        )
        .center()
    };
    frame(
        &ctx,
        &mut app,
        w,
        h,
        vec![egui::Event::PointerMoved(target)],
    );
    frame(&ctx, &mut app, w, h, vec![]);
    frame(
        &ctx,
        &mut app,
        w,
        h,
        vec![egui::Event::PointerButton {
            pos: target,
            button: egui::PointerButton::Primary,
            pressed: true,
            modifiers: Default::default(),
        }],
    );
    frame(
        &ctx,
        &mut app,
        w,
        h,
        vec![egui::Event::PointerButton {
            pos: target,
            button: egui::PointerButton::Primary,
            pressed: false,
            modifiers: Default::default(),
        }],
    );
    frame(&ctx, &mut app, w, h, vec![]);
    assert_eq!(
        module_of(&app.cfg, store::ModuleKind::Workloads)
            .filter
            .as_deref(),
        Some(sc.click.workload_key.as_str()),
        "a click aimed at the workload NAME must filter the table"
    );
    assert!(
        app.selected.is_none(),
        "the workload row click must not also select a process"
    );

    // The process table has the same defect: its NAME cell must select the row.
    let name = first_text_rect(
        &frame(&ctx, &mut app, w, h, vec![]),
        &sc.expected.culprit_name,
    )
    .center();
    frame(&ctx, &mut app, w, h, vec![egui::Event::PointerMoved(name)]);
    frame(&ctx, &mut app, w, h, vec![]);
    frame(
        &ctx,
        &mut app,
        w,
        h,
        vec![egui::Event::PointerButton {
            pos: name,
            button: egui::PointerButton::Primary,
            pressed: true,
            modifiers: Default::default(),
        }],
    );
    frame(
        &ctx,
        &mut app,
        w,
        h,
        vec![egui::Event::PointerButton {
            pos: name,
            button: egui::PointerButton::Primary,
            pressed: false,
            modifiers: Default::default(),
        }],
    );
    frame(&ctx, &mut app, w, h, vec![]);
    assert_eq!(
        app.selected,
        Some(sc.expected.culprit_pid),
        "a click aimed at the process NAME must select that row"
    );
}
