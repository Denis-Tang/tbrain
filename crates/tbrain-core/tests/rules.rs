use serde_json::{json, to_value};
use tbrain_core::config::TbrainConfig;
use tbrain_core::contract::write_default_contract;
use tbrain_core::rules::{resolve_effective_rules, resolve_memory_rules};
use tbrain_core::storage::{parse_change_line, IndexMeta, ProjectStore};

fn project(root: &std::path::Path, paths: Vec<String>) -> (TbrainConfig, ProjectStore) {
    let mut cfg = TbrainConfig {
        memory_root: root.join("memory"),
        ..Default::default()
    };
    let p = cfg.upsert_project("Demo".into(), paths);
    let store = ProjectStore::new(&cfg.memory_root, &p.id, &p.name);
    store.ensure_initialized().unwrap();
    let meta: IndexMeta = serde_json::from_value(json!({
        "rules": [{"id":"R1","text":"长期","source_ref":"sessions/a.md#U1","updated_at":"2026-01-01"}],
        "candidate_rules": (["R2", "R3"].map(|id| json!({
            "id":id,"text":"候选","source_ref":"sessions/a.md#U2",
            "reason":"待审批","created_at":"2026-01-02"
        })))
    })).unwrap();
    store.write_index_and_meta(&meta).unwrap();
    (cfg, store)
}

#[test]
fn rules_views_show_only_active_rules_with_version_and_level() {
    let tmp = tempfile::tempdir().unwrap();
    let (cfg, store) = project(tmp.path(), vec![tmp.path().display().to_string()]);
    // Legacy pending changes and candidates are no longer part of any rules view.
    let mut changes = [
        "- [PENDING | NEW_RULE | 2026-01-01T00:00:00Z | id:chg_a] 第 1 轮 (U1)",
    ]
    .map(|line| parse_change_line(line, "a", "sessions/a.md").unwrap())
    .to_vec();
    store.save_pending(&mut changes).unwrap();
    let memory = resolve_memory_rules(&cfg, "demo").unwrap();
    assert_eq!(memory.rules.len(), 1);
    let report = resolve_effective_rules(&cfg, "demo", None).unwrap();
    assert_eq!(report.effective_rules.len(), 1);
    assert_eq!(report.effective_rules[0].text, "v1 · 原则 · 全项目 · 长期");
    let json = to_value(report).unwrap();
    assert!(json.get("pending_overrides").is_none() && json.get("candidate_rules").is_none());
}

#[test]
fn missing_repo_keeps_memory_but_unknown_project_still_fails() {
    let tmp = tempfile::tempdir().unwrap();
    let (cfg, _) = project(tmp.path(), vec![]);
    let report = resolve_effective_rules(&cfg, "DEMO", None).unwrap();
    assert!(!report.contract_present);
    assert!(!report.git.is_git);
    assert_eq!(report.effective_rules[0].level, "L2");
    assert!(resolve_effective_rules(&cfg, "missing", None).is_err());
}

#[test]
fn non_git_contract_still_loads_like_verify() {
    let tmp = tempfile::tempdir().unwrap();
    let (cfg, _) = project(tmp.path(), vec![tmp.path().display().to_string()]);
    write_default_contract(tmp.path(), "Demo").unwrap();
    let report = resolve_effective_rules(&cfg, "demo", None).unwrap();
    assert!(!report.git.is_git);
    // Same as before decoupling: `verify` works without Git, so the contract stays visible.
    assert!(report.contract_present);
    assert!(report.effective_rules.iter().any(|r| r.id == "R1" && r.level == "L2"));
}
