use serde_json::{json, to_value};
use tbrain_core::config::TbrainConfig;
use tbrain_core::contract::write_default_contract;
use tbrain_core::rules::{resolve_effective_rules, resolve_memory_rules, review_candidate_rule};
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
fn pending_history_has_status_without_becoming_effective_rules() {
    let tmp = tempfile::tempdir().unwrap();
    let (cfg, store) = project(tmp.path(), vec![tmp.path().display().to_string()]);
    let mut changes = [
        "- [PENDING | NEW_RULE | 2026-01-01T00:00:00Z | id:chg_a] 第 1 轮 (U1)",
        "- [PENDING | REVOKE | 2026-01-02T00:00:00Z | id:chg_b] 第 2 轮 (U2) | 取代: chg_a",
    ]
    .map(|line| parse_change_line(line, "a", "sessions/a.md").unwrap())
    .to_vec();
    store.save_pending(&mut changes).unwrap();
    let memory = resolve_memory_rules(&cfg, "demo").unwrap();
    assert_eq!(memory.rules[0].id, "R1");
    assert_eq!(memory.candidate_rules.len(), 2);
    let report = resolve_effective_rules(&cfg, "demo", None).unwrap();
    assert_eq!(report.effective_rules.len(), 1);
    assert_eq!(report.effective_rules[0].id, "R1");
    assert!(report.effective_rules.iter().all(|r| r.level != "L1"));
    let json = to_value(report).unwrap();
    let pending = &json["pending_overrides"];
    assert_eq!(pending, &to_value(&memory.pending).unwrap());
    assert_eq!(pending[1]["status"], "superseded");
    assert_eq!(pending[1]["superseded_by"], "chg_b");
    assert_eq!(pending[1]["superseded_at"], changes[0].user_timestamp);
    assert_eq!(pending[0]["status"], "current");
    assert!(pending[0].get("superseded_by").is_none());
    assert!(pending[0].get("superseded_at").is_none());
    for (i, change) in changes.iter().enumerate() {
        for (key, value) in to_value(change).unwrap().as_object().unwrap() {
            assert_eq!(pending[i].get(key), Some(value));
        }
    }
}

#[test]
fn missing_repo_keeps_memory_but_unknown_project_still_fails() {
    let tmp = tempfile::tempdir().unwrap();
    let (cfg, _) = project(tmp.path(), vec![]);
    let report = resolve_effective_rules(&cfg, "DEMO", None).unwrap();
    assert!(!report.contract_present);
    assert!(!report.git.is_git);
    assert_eq!(report.effective_rules[0].level, "L2");
    assert_eq!(report.candidate_rules.len(), 2);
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

#[test]
fn review_candidates_without_repo() {
    let tmp = tempfile::tempdir().unwrap();
    let (cfg, store) = project(tmp.path(), vec![]);
    review_candidate_rule(&cfg, "demo", None, "R2", true).unwrap();
    review_candidate_rule(&cfg, "demo", None, "R3", false).unwrap();
    let meta = store.load_index_meta().unwrap();
    assert!(meta.candidate_rules.is_empty());
    assert_eq!(meta.rules.len(), 2);
    assert_eq!(meta.rules[1].id, "R2");
}
