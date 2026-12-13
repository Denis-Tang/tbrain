use std::fs;
use std::process::Command;

// MEMORY_RULES S17: a process marked as a subagent cannot change rules.
#[test]
fn a_process_marked_as_subagent_cannot_flag() {
    let root = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("flag-worker-{}", std::process::id()));
    let home = root.join("home");
    fs::create_dir_all(&home).unwrap();
    let config = serde_json::json!({
        "memory_root": root.join("memory"),
        "projects": [{"id": "demo", "name": "Demo", "paths": [root]}]
    });
    fs::write(home.join("config.json"), config.to_string()).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_tbrain"))
        .env("TBRAIN_HOME", &home)
        .env("TBRAIN_ROLE", "worker")
        .args(["flag", "--project", "demo", "--host-key", "codex:s1", "--op", "add", "--quote", "x"])
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("标记为子任务"), "{out:?}");
    assert!(!root.join("memory").join("demo").join("state").exists());
    fs::remove_dir_all(root).unwrap();
}
