//! Issue #137: the host-local `ebbtop-agent --spike-record-clear` deletion.
//!
//! Runs the real binary, so this covers argument dispatch, state-dir
//! resolution, what it removes (the file and a stray rewrite sibling) and
//! what it prints. There is no remote deletion surface to test: the agent
//! never serves this over the WebSocket.

use std::fs;
use std::path::Path;
use std::process::Command;

fn clear_cmd(dir: &Path) -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_ebbtop-agent"));
    c.arg("--spike-record-clear")
        .env("EBBTOP_STATE_DIR", dir)
        .env_remove("EBBTOP_AGENT_SPIKE_RECORD");
    c
}

#[test]
fn clear_removes_the_file_and_reports_an_absent_one() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("spike-observations.jsonl");

    // Nothing recorded yet: success, and the operator is told so.
    let out = clear_cmd(dir.path()).output().unwrap();
    assert!(out.status.success());
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.contains("no observation file at"),
        "stdout: {stdout}"
    );

    fs::write(&path, "{\"ts_ms\":1}\n").unwrap();
    // A rewrite interrupted before its rename can leave this sibling.
    fs::write(
        dir.path().join("spike-observations.jsonl.tmp"),
        "{\"ts_ms\":2}\n",
    )
    .unwrap();

    let out = clear_cmd(dir.path()).output().unwrap();
    assert!(out.status.success());
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("removed"), "stdout: {stdout}");
    assert!(!path.exists(), "the observation file must be gone");
    assert!(
        !dir.path().join("spike-observations.jsonl.tmp").exists(),
        "the rewrite sibling must be gone too"
    );

    // Idempotent: a second clear is still success and says there was nothing.
    let out = clear_cmd(dir.path()).output().unwrap();
    assert!(out.status.success());
    assert!(
        String::from_utf8_lossy(&out.stdout).contains("no observation file at"),
        "second clear must be a reported no-op"
    );
}
