use std::process::Command;
#[test]
fn support_collect_and_preview_work_without_creating_agent_state_and_send_requires_consent() {
    let dir = tempfile::tempdir().unwrap();
    let state = dir.path().join("missing-agent-state");
    let output = dir.path().join("report.json");
    let executable = env!("CARGO_BIN_EXE_hopsense-agent");
    let run = Command::new(executable)
        .arg("--state-dir")
        .arg(&state)
        .args([
            "support",
            "collect",
            "--description",
            "Cannot start the application",
            "--output",
        ])
        .arg(&output)
        .arg("--log-dir")
        .arg(&state)
        .output()
        .unwrap();
    assert!(
        run.status.success(),
        "{}",
        String::from_utf8_lossy(&run.stderr)
    );
    assert!(!state.exists());
    let preview = Command::new(executable)
        .args(["support", "preview", "--file"])
        .arg(&output)
        .output()
        .unwrap();
    assert!(preview.status.success());
    let value: serde_json::Value = serde_json::from_slice(&preview.stdout).unwrap();
    assert!(value["id"].as_str().unwrap().starts_with("sr_"));
    let send = Command::new(executable)
        .arg("--state-dir")
        .arg(&state)
        .args(["support", "send", "--file"])
        .arg(&output)
        .output()
        .unwrap();
    assert!(!send.status.success());
    assert!(String::from_utf8_lossy(&send.stderr).contains("consent"));
    assert!(!state.exists());
}
