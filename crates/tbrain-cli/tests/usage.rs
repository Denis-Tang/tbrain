use serde_json::{json, Value};
use std::fs;
use std::io::Write;
use std::process::{Command, Stdio};

#[test]
fn cli_logs_only_metadata_under_home_and_usage_is_read_only() {
    let root = std::path::Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("usage-{}", std::process::id()));
    let home = root.join("home");
    let memory = root.join("memory");
    fs::create_dir(&root).unwrap();
    fs::create_dir(&home).unwrap();
    let config = json!({
        "memory_root": memory,
        "projects": [{"id":"demo", "name":"Example", "paths":[root]}]
    });
    fs::write(home.join("config.json"), config.to_string()).unwrap();
    let cli = || {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_tbrain"));
        cmd.env("TBRAIN_HOME", &home)
            .env("TBRAIN_ROLE", "commander")
            .env("TBRAIN_USAGE_LOG", "1");
        cmd
    };
    let run = |args: &[&str], success: bool| {
        let out = cli().args(args).output().unwrap();
        assert_eq!(out.status.success(), success, "{out:?}");
        String::from_utf8(out.stdout).unwrap()
    };
    let dir = home.join("usage");
    let empty: Value = serde_json::from_str(&run(&["usage", "--json"], true)).unwrap();
    assert_eq!(empty["total"], 0);
    assert!(!dir.exists());
    let mut hook = cli()
        .args(["hook", "--host", "pi", "--event", "pre_invocation"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let payload = json!({"cwd":root, "session_id":"sample", "prompt":"PRIVATE_prompt"});
    hook.stdin
        .take()
        .unwrap()
        .write_all(payload.to_string().as_bytes())
        .unwrap();
    let output = hook.wait_with_output().unwrap();
    assert!(output.status.success());
    let body: Value = serde_json::from_slice(&output.stdout).unwrap();
    let context = body["additionalContext"].as_str().unwrap();
    assert!(
        !context.contains("verify")
            && !context.contains("ratchet")
            && !context.contains("contract")
    );
    let exe = env!("CARGO_BIN_EXE_tbrain").replace('\\', "/");
    let exe = if exe.contains(' ') {
        format!("\"{exe}\"")
    } else {
        exe
    };
    assert!(context.contains(&format!(
        "{exe} search --project \"demo\" --query \"<关键词>\"`。关键词用记忆原文的语言"
    )));
    assert!(context.contains(&format!("{exe} read --project \"demo\" --target \"")));
    for hint in [
        "--page 2",
        // Readers sent straight to one message missed the rest of the session (LoCoMo, 2026-12-13).
        "先读整场",
        "分开搜",
    ] {
        assert!(context.contains(hint), "{context}");
    }
    run(
        &[
            "flag",
            "--project",
            "demo",
            "--host-key",
            "pi:sample",
            "--op",
            "add",
            "--quote",
            "PRIVATE_prompt",
            "--title",
            "PRIVATE_title",
            "--level",
            "constraint",
            "--scope",
            "project",
        ],
        true,
    );
    let query = format!("PRIVATE_query{}", "陶".repeat(201));
    run(&["search", "--project", "demo", "--query", &query], true);
    run(
        &["read", "--project", "demo", "--target", "PRIVATE_target"],
        false,
    );
    run(&["list", "--project", "PRIVATE_error"], false);
    assert!(!memory.join("_usage").exists());
    let path = fs::read_dir(&dir).unwrap().next().unwrap().unwrap().path();
    let log = fs::read_to_string(&path).unwrap();
    assert!(!log.contains("PRIVATE_") && !log.contains('陶'));
    let rows: Vec<Value> = log
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(rows.len(), 5);
    assert!(rows
        .iter()
        .all(|row| row.get("query").is_none() && row.get("error").is_none()));
    assert_eq!(rows[3]["error_kind"], "not_found");
    assert_eq!(rows[4]["error_kind"], "not_found");
    let summary: Value =
        serde_json::from_str(&run(&["usage", "--days", "1", "--json"], true)).unwrap();
    assert_eq!(summary["days"], 1);
    assert_eq!(summary["total"], 5);
    assert_eq!(summary["errors"]["not_found"], 2);
    assert!(run(&["usage"], true).contains("pre_invocation"));
    assert!(cli()
        .env("TBRAIN_USAGE_LOG", "0")
        .args(["list", "--project", "demo"])
        .output()
        .unwrap()
        .status
        .success());
    assert_eq!(fs::read_to_string(&path).unwrap(), log);
    fs::rename(&dir, memory.join("_usage")).unwrap();
    fs::write(&dir, "blocked").unwrap();
    run(&["list", "--project", "demo"], true);
    assert_eq!(
        fs::read_to_string(memory.join("_usage").join(path.file_name().unwrap())).unwrap(),
        log
    );
    fs::remove_dir_all(root).unwrap();
}
