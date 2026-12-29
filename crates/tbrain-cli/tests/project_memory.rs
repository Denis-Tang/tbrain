use serde_json::{json, Value};
use std::fs;
use std::path::Path;
use std::process::Command;

#[test]
fn rules_json_reports_damage_when_present() {
    let root =
        Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("rules-damage-{}", std::process::id()));
    let memory = root.join("memory");
    let sessions = memory.join("demo/sessions");
    fs::create_dir_all(&sessions).unwrap();
    fs::write(
        root.join("config.json"),
        json!({
            "memory_root": memory,
            "projects": [{"id": "demo", "name": "Example Project"}],
        })
        .to_string(),
    )
    .unwrap();
    let rules = || {
        let out = Command::new(env!("CARGO_BIN_EXE_tbrain"))
            .env("TBRAIN_HOME", &root)
            .env("TBRAIN_USAGE_LOG", "0")
            .args(["rules", "--project", "EXAMPLE PROJECT", "--json"])
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        serde_json::from_slice::<Value>(&out.stdout).unwrap()
    };

    assert_eq!(
        rules(),
        json!({"project_id": "demo", "project_name": "Example Project", "rules": []})
    );
    fs::write(sessions.join("broken.md"), [0xff]).unwrap();
    let report = rules();
    assert_eq!(report["project_id"], "demo");
    assert_eq!(report["rules"], json!([]));
    let damage = report["damage"].as_str().unwrap();
    assert!(damage.contains("sessions/broken.md"), "{damage}");
    assert!(damage.contains("reindex --write"), "{damage}");
    fs::remove_dir_all(root).unwrap();
}
