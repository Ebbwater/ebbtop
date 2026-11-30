//! Regression test for issue 17: `--probe --token-file agent.env` must name
//! the expected token-only file instead of producing an opaque HTTP 400.

use std::fs;
use std::process::Command;

#[test]
fn probe_refuses_an_env_file_and_names_the_token_file() {
    let dir = tempfile::tempdir().unwrap();
    let env = dir.path().join("agent.env");
    fs::write(
        &env,
        "EBBTOP_BIND=100.99.193.22\nEBBTOP_TOKEN=secret-token-value\n",
    )
    .unwrap();

    let out = Command::new(env!("CARGO_BIN_EXE_ebbtop-agent"))
        .args([
            "--probe",
            "127.0.0.1:1",
            "--token-file",
            env.to_str().unwrap(),
        ])
        .env_remove("EBBTOP_TOKEN")
        .output()
        .unwrap();
    assert!(!out.status.success(), "must refuse before dialing");
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.contains("ebbtop.token"),
        "error must name the expected file: {stdout}"
    );
    assert!(
        !stdout.contains("secret-token-value"),
        "error must not leak the token: {stdout}"
    );
    assert!(
        !stdout.contains("400"),
        "error must not be the opaque handshake failure: {stdout}"
    );
}
