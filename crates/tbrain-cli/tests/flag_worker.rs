use std::fs;
use std::process::Command;
use std::io::Write;
use std::process::Stdio;
use serde_json::{json, Value};

#[test]
fn claudecode_marks_only_antigravity_cli_as_worker() {
    let root = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("agy-role-{}", std::process::id()));
    fs::create_dir_all(&root).unwrap();
    let memory = root.join("memory");
    fs::write(root.join("config.json"), json!({
        "memory_root": memory, "role_policy": {"ignore_subprocesses": false},
        "projects": [{"id": "demo", "name": "Demo", "paths": [root]}]
    }).to_string()).unwrap();
    let run = |host: &str, field: &str, path: &str, inherited: bool| {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_tbrain"));
        cmd.env("TBRAIN_HOME", &root).env_remove("TBRAIN_ROLE").env_remove("TBRAIN_IGNORE").env_remove("CLAUDECODE");
        if inherited {
            cmd.env("CLAUDECODE", "1");
        }
        let mut child = cmd.args(["hook", "--host", host, "--event", "session_start"])
            .stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
        let payload = json!({"workspacePaths":[root], "conversationId":"test", (field): path});
        child.stdin.take().unwrap().write_all(payload.to_string().as_bytes()).unwrap();
        let out = child.wait_with_output().unwrap();
        assert!(out.status.success());
        serde_json::from_slice::<Value>(&out.stdout).unwrap()
    };
    let cli = r"C:\test\antigravity-cli\log.jsonl";
    for (field, path) in [("transcriptPath", cli), ("artifactDirectoryPath", "/test/antigravity-cli/artifacts")] {
        assert_eq!(run("antigravity", field, path, true), json!({}));
        assert!(!memory.exists());
    }
    assert_ne!(run("antigravity", "transcriptPath", cli, false), json!({}));
    assert_ne!(run("antigravity", "transcriptPath", "/antigravity-cli-old/log", true), json!({}));
    assert_ne!(run("pi", "transcriptPath", cli, true), json!({}));
    fs::remove_dir_all(root).unwrap();
}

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
