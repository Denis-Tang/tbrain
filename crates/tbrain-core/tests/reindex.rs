use chrono::{TimeZone, Utc};
use std::fs;
use std::path::Path;
use tbrain_core::config::TbrainConfig;
use tbrain_core::flag::{pending_statuses, record_flag, FlagRequest};
use tbrain_core::reindex::{reindex, reindex_with, reindex_with_resolution, Mode};
use tbrain_core::rules::review_candidate_rule;
use tbrain_core::storage::{CandidateRule, ChangeKind, LongTermRule, PendingChange, ProjectStore};

fn fixture(path: &Path) -> (TbrainConfig, ProjectStore) {
    let mut cfg = TbrainConfig {
        memory_root: path.join("memory"),
        ..Default::default()
    };
    let project = cfg.upsert_project("Demo".into(), vec![path.display().to_string()]);
    let store = ProjectStore::new(&cfg.memory_root, &project.id, &project.name);
    (cfg, store)
}

fn flag(
    cfg: &TbrainConfig,
    kind: ChangeKind,
    supersedes: Option<String>,
    target_rule: Option<String>,
    note: Option<String>,
) -> PendingChange {
    record_flag(
        cfg,
        FlagRequest {
            project_id: cfg.projects[0].id.clone(),
            // These tests flag the session that spoke last, named explicitly.
            host_key: ProjectStore::new(&cfg.memory_root, &cfg.projects[0].id, &cfg.projects[0].name)
                .load_active_state()
                .unwrap()
                .latest_host_key
                .unwrap(),
            kind,
            supersedes,
            target_rule,
            note,
            round_override: None,
        },
    )
    .unwrap()
}

#[test]
fn seeded_flags_round_trip_across_sessions_and_forks() {
    for mut seed in [1u32, 17, 12345, 0xabcdef] {
        let tmp = tempfile::tempdir().unwrap();
        let (cfg, store) = fixture(tmp.path());
        let mut ids = Vec::<String>::new();
        for i in 0..24 {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            let at = Utc.with_ymd_and_hms(2026, 3, i / 3 + 1, 12, 0, 0).unwrap();
            store
                .append_message(
                    "test",
                    &format!("s{}", seed % 3),
                    "user",
                    &format!("决定 {i}\n## 变更区\n- [PENDING | pasted text]"),
                    at,
                )
                .unwrap();
            let kind = match (seed >> 8) % 3 {
                0 => ChangeKind::NewRule,
                1 => ChangeKind::Conflict,
                _ => ChangeKind::Revoke,
            };
            let previous = match i % 5 {
                0 => None,
                4 => Some(ids[seed as usize % ids.len()].clone()),
                _ => ids.last().cloned(),
            };
            let target = (seed & 1 == 0).then(|| format!("R{}", seed % 4));
            let note =
                (i % 4 != 0).then(|| format!(" 原话 | 备注: {i}\n- [WITHDRAWN | chg_x | t]"));
            ids.push(flag(&cfg, kind, previous, target, note).id);
        }
        let mut original = store.load_pending().unwrap();
        assert!(original.iter().any(|p| p.kind == ChangeKind::Revoke));
        assert!(reindex(&store, Mode::Check).unwrap().differences.is_empty());
        fs::remove_file(store.pending_path()).unwrap();
        fs::remove_file(store.active_state_path()).unwrap();
        fs::remove_file(store.index_meta_path()).unwrap();
        fs::remove_file(store.index_path()).unwrap();
        let report = reindex(&store, Mode::Write).unwrap();
        assert_eq!(report.pending_count, original.len());
        assert!(report.backups.is_empty());
        let mut rebuilt = store.load_pending().unwrap();
        original.sort_by_key(|p| p.id.clone());
        rebuilt.sort_by_key(|p| p.id.clone());
        assert_eq!(original, rebuilt);
        for (a, b) in pending_statuses(&original)
            .iter()
            .zip(pending_statuses(&rebuilt))
        {
            assert_eq!(a.superseded_by, b.superseded_by);
            assert_eq!(a.status, b.status);
        }
        assert!(reindex(&store, Mode::Check).unwrap().differences.is_empty());
    }
}

#[test]
fn legacy_migration_only_appends_and_backs_up_once() {
    let tmp = tempfile::tempdir().unwrap();
    let (cfg, store) = fixture(tmp.path());
    assert!(reindex(&store, Mode::Check).unwrap().differences.is_empty());
    assert!(!store.root.exists());
    let at = Utc.with_ymd_and_hms(2024, 1, 1, 0, 0, 0).unwrap();
    store
        .append_message("test", "s", "user", "old", at)
        .unwrap();
    let first = flag(&cfg, ChangeKind::NewRule, None, None, None);
    let last = flag(
        &cfg,
        ChangeKind::Conflict,
        Some(first.id.clone()),
        Some("R1".into()),
        Some("update".into()),
    );
    let path = store.root.join(&last.session_rel_path);
    let old = fs::read_to_string(&path)
        .unwrap()
        .lines()
        .map(|l| l.split(" | 打标时间:").next().unwrap())
        .collect::<Vec<_>>()
        .join("\r\n");
    fs::write(&path, &old).unwrap();
    for dir in ["_usage", "sessions/_usage", "pruned"] {
        let dir = store.root.join(dir);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("copy.md"), &old).unwrap();
    }
    let pending = fs::read(store.pending_path()).unwrap();
    fs::remove_file(store.root.join(".tbrain.lock")).unwrap();
    let diff = reindex(&store, Mode::Check).unwrap().differences;
    // Legacy lines fall back to the user's message time, losing both flag creation times.
    assert_eq!(diff.len(), 3);
    assert_eq!(diff.iter().filter(|d| d.contains(".created_at")).count(), 2);
    assert!(diff
        .iter()
        .any(|d| d.contains("supersedes") && d.contains(&last.id)));
    assert!(!store.root.join(".tbrain.lock").exists());
    assert_eq!(fs::read_to_string(&path).unwrap(), old);
    let migrated = reindex(&store, Mode::Migrate).unwrap();
    assert!(migrated.differences.is_empty());
    assert_eq!(migrated.backups.len(), 1);
    assert_eq!(
        fs::read_to_string(store.root.join(&migrated.backups[0])).unwrap(),
        old
    );
    let after = fs::read_to_string(&path).unwrap();
    let (head, body) = old.split_once("## 会话原话").unwrap();
    assert!(after.starts_with(head) && after.ends_with(body));
    assert!(!after.replace("\r\n", "").contains('\n'));
    assert!(after.contains("- [SUPPLEMENT | ") && after.contains(&first.id));
    assert!(reindex(&store, Mode::Check).unwrap().differences.is_empty());
    assert_eq!(reindex(&store, Mode::Migrate).unwrap().migrated, 0);
    assert_eq!(fs::read(store.pending_path()).unwrap(), pending);
    let report = reindex(&store, Mode::Write).unwrap();
    assert_eq!(report.backups.len(), 1);
    assert!(report.backups[0].starts_with("pending.json.bak-"));
    assert_eq!(
        fs::read(store.root.join(&report.backups[0])).unwrap(),
        pending
    );
    assert!(store.load_pending().unwrap().contains(&last));
    let mut reordered = store.load_pending().unwrap();
    reordered.reverse();
    reordered[0].session_rel_path = reordered[0].session_rel_path.replace('/', "\\");
    reordered[0].user_timestamp = reordered[0].user_timestamp.replace("+00:00", "Z");
    fs::write(
        store.pending_path(),
        serde_json::to_vec(&reordered).unwrap(),
    )
    .unwrap();
    assert!(reindex(&store, Mode::Check).unwrap().differences.is_empty());
}

#[test]
fn differing_creation_time_blocks_write_even_when_user_timestamp_matches() {
    let tmp = tempfile::tempdir().unwrap();
    let (cfg, store) = fixture(tmp.path());
    let at = Utc.with_ymd_and_hms(2024, 1, 1, 0, 0, 0).unwrap();
    store
        .append_message("test", "s", "user", "决定", at)
        .unwrap();
    let mut change = flag(&cfg, ChangeKind::NewRule, None, None, None);
    // created_at is an independent fact. Both sides already have an explicit flag time.
    change.created_at = "2025-01-01T00:00:00Z".into();
    store.save_pending(&mut vec![change.clone()]).unwrap();
    for mode in [Mode::Check, Mode::Migrate] {
        let report = reindex(&store, mode).unwrap();
        assert_eq!(report.differences, report.lossy_differences);
        assert_eq!(report.differences.len(), 1);
        assert!(report.differences[0].contains(".created_at"));
        assert!(report.differences[0].contains(&change.created_at));
    }
    assert!(reindex(&store, Mode::Write).is_err());
    assert_eq!(store.load_pending().unwrap(), [change]);
}

#[test]
fn approval_and_rejection_restore_only_reviewed_rules() {
    let tmp = tempfile::tempdir().unwrap();
    let (cfg, store) = fixture(tmp.path());
    store
        .append_message("test", "s", "user", "approve", Utc::now())
        .unwrap();
    let mut meta = store.load_index_meta().unwrap();
    let source = format!("{}#U1", meta.sessions[0].raw_rel_path);
    let candidate = |id: &str, source_ref: &str| CandidateRule {
        id: id.into(),
        source_ref: source_ref.into(),
        text: format!("规则 {id}\n新行"),
        basis: "user_stated".into(),
        quote: Some("approve".into()),
        reason: "review".into(),
        supersedes_rule_id: Some("old".into()),
        created_at: "2024-01-01".into(),
    };
    meta.candidate_rules = vec![
        candidate("R2", &source),
        candidate("R3", ""),
        candidate("R4", ""),
    ];
    meta.rules.push(LongTermRule {
        id: "old".into(),
        source_ref: source.clone(),
        text: "old".into(),
        updated_at: "2023-01-01".into(),
        basis: "user_stated".into(),
        quote: None,
        ..Default::default()
    });
    store.write_index_and_meta(&meta).unwrap();
    review_candidate_rule(&cfg, &store.project_id, None, "R2", true).unwrap();
    review_candidate_rule(&cfg, &store.project_id, None, "R3", false).unwrap();
    let expected = store.load_index_meta().unwrap();
    assert!(fs::read_to_string(store.root.join("decisions.md"))
        .unwrap()
        .contains("reject"));
    let report = reindex(&store, Mode::Check).unwrap();
    assert_eq!(report.decisions, ["approve R2", "reject R3"]);
    assert!(report.differences.is_empty());
    store.write_index_and_meta(&meta).unwrap();
    assert!(!reindex(&store, Mode::Check).unwrap().differences.is_empty());
    reindex(&store, Mode::Write).unwrap();
    let actual = store.load_index_meta().unwrap();
    assert_eq!(actual.rules, expected.rules);
    assert_eq!(actual.retired_rules, expected.retired_rules);
    assert_eq!(actual.candidate_rules, expected.candidate_rules);
    assert_eq!(actual.sessions.len(), 1);
    fs::remove_file(store.index_meta_path()).unwrap();
    fs::remove_file(store.index_path()).unwrap();
    reindex(&store, Mode::Write).unwrap();
    let actual = store.load_index_meta().unwrap();
    assert_eq!(actual.rules, expected.rules);
    assert_eq!(actual.retired_rules, expected.retired_rules);
    assert!(actual.candidate_rules.is_empty());
    assert!(reindex(&store, Mode::Check).unwrap().differences.is_empty());
}

#[test]
fn legacy_resolved_pending_lines_are_not_resurrected_by_write() {
    let tmp = tempfile::tempdir().unwrap();
    let (cfg, store) = fixture(tmp.path());
    let at = Utc.with_ymd_and_hms(2026, 3, 1, 12, 0, 0).unwrap();
    store.append_message("test", "s1", "user", "旧决定：缓存 TTL 300s", at).unwrap();
    let merged_long_ago = flag(&cfg, ChangeKind::NewRule, None, None, Some("300s".into()));
    store.append_message("test", "s1", "user", "新增：重试 3 次", at).unwrap();
    let still_pending = flag(&cfg, ChangeKind::NewRule, None, None, Some("重试 3 次".into()));
    // Simulate an old version: the change was merged and dropped from pending.json,
    // but no status record was ever written to Markdown.
    let mut pending: Vec<_> = store
        .load_pending()
        .unwrap()
        .into_iter()
        .filter(|p| p.id != merged_long_ago.id)
        .collect();
    store.save_pending(&mut pending).unwrap();

    let check = reindex(&store, Mode::Check).unwrap();
    assert!(check.differences.iter().any(|d| d.contains(&merged_long_ago.id)));
    let err = reindex(&store, Mode::Write).err().expect("write must be refused").to_string();
    assert!(err.contains("--migrate"), "{err}");
    assert_eq!(store.load_pending().unwrap().len(), 1, "refused write must not touch pending.json");

    let resolved = reindex_with_resolution(&store, Mode::Migrate, false, Some(&[])).unwrap();
    assert_eq!(resolved.migrated, 1);
    assert_eq!(resolved.pending_count, 1);
    assert!(
        fs::read_to_string(store.root.join(&merged_long_ago.session_rel_path))
            .unwrap()
            .contains("按用户确认补录")
    );
    assert!(reindex(&store, Mode::Check).unwrap().differences.is_empty());
    reindex(&store, Mode::Write).unwrap();
    let ids: Vec<_> = store.load_pending().unwrap().into_iter().map(|p| p.id).collect();
    assert_eq!(ids, vec![still_pending.id]);
}

#[test]
fn interrupted_flag_survives_migration_and_selective_legacy_resolution() {
    let tmp = tempfile::tempdir().unwrap();
    let (cfg, store) = fixture(tmp.path());
    store
        .append_message("test", "s", "user", "决定", Utc::now())
        .unwrap();
    let legacy = flag(&cfg, ChangeKind::NewRule, None, None, None);
    store.save_pending(&mut vec![]).unwrap();
    let before = fs::read(store.pending_path()).unwrap();
    let interrupted = flag(&cfg, ChangeKind::Conflict, None, None, None);
    // Restore the JSON snapshot from just before flag's second write.
    fs::write(store.pending_path(), &before).unwrap();
    let path = store.root.join(&interrupted.session_rel_path);
    let session = fs::read(&path).unwrap();
    let report = reindex(&store, Mode::Migrate).unwrap();
    assert_eq!(report.migrated, 0);
    assert!(report.backups.is_empty());
    assert_eq!(fs::read(&path).unwrap(), session);
    assert_eq!(report.lossy_differences.len(), 2);
    assert!(report
        .lossy_differences
        .iter()
        .all(|d| d.contains("歧义：仅 Markdown 待合并")));

    let report = reindex_with_resolution(&store, Mode::Migrate, false, Some(&[legacy.id])).unwrap();
    assert_eq!(report.migrated, 1);
    assert_eq!(report.lossy_differences.len(), 1);
    assert!(report.lossy_differences[0].contains(&interrupted.id));
    assert_eq!(
        fs::read(store.root.join(&report.backups[0])).unwrap(),
        session
    );
    assert!(reindex(&store, Mode::Write).is_err());
    let forced = reindex_with(&store, Mode::Write, true).unwrap();
    assert_eq!(
        fs::read(store.root.join(&forced.backups[0])).unwrap(),
        before
    );
    assert_eq!(store.load_pending().unwrap(), [interrupted]);
}

#[test]
fn write_restores_supersedes_dropped_by_legacy_json_writer() {
    let tmp = tempfile::tempdir().unwrap();
    let (cfg, store) = fixture(tmp.path());
    store
        .append_message("test", "s", "user", "决定", Utc::now())
        .unwrap();
    let first = flag(&cfg, ChangeKind::NewRule, None, None, None);
    let second = flag(
        &cfg,
        ChangeKind::Conflict,
        Some(first.id.clone()),
        None,
        None,
    );
    let mut legacy = second.clone();
    legacy.supersedes = None;
    store.save_pending(&mut vec![first, legacy]).unwrap();
    let report = reindex(&store, Mode::Write).unwrap();
    assert!(report.lossy_differences.is_empty());
    assert_eq!(report.differences, report.additive_differences);
    assert_eq!(report.differences.len(), 1);
    assert!(report.differences[0].contains(".supersedes"));
    assert!(store.load_pending().unwrap().contains(&second));
    assert!(reindex(&store, Mode::Check).unwrap().differences.is_empty());
}

#[test]
fn mixed_differences_block_write_until_the_json_only_field_is_migrated() {
    let tmp = tempfile::tempdir().unwrap();
    let (cfg, store) = fixture(tmp.path());
    store
        .append_message("test", "s", "user", "决定", Utc::now())
        .unwrap();
    let mut change = flag(&cfg, ChangeKind::NewRule, None, None, Some("记录".into()));
    change.note = Some(String::new());
    change.target_rule = Some("R1".into());
    store.save_pending(&mut vec![change]).unwrap();
    let report = reindex(&store, Mode::Check).unwrap();
    assert!(report.other_differences().is_empty());
    let json = serde_json::to_value(report).unwrap();
    assert_eq!(json["differences"].as_array().unwrap().len(), 2);
    assert!(json["lossy_differences"][0]
        .as_str()
        .unwrap()
        .contains(".target_rule"));
    assert!(json["additive_differences"][0]
        .as_str()
        .unwrap()
        .contains(".note"));
    assert!(reindex(&store, Mode::Write).is_err());
    assert!(reindex(&store, Mode::Migrate)
        .unwrap()
        .lossy_differences
        .is_empty());
    reindex(&store, Mode::Write).unwrap();
    let pending = store.load_pending().unwrap();
    assert_eq!(pending[0].target_rule.as_deref(), Some("R1"));
    assert_eq!(pending[0].note.as_deref(), Some("记录"));
}

#[test]
fn write_backs_up_all_existing_files_before_rebuilding_index() {
    let tmp = tempfile::tempdir().unwrap();
    let (cfg, store) = fixture(tmp.path());
    store
        .append_message("test", "s", "user", "决定", Utc::now())
        .unwrap();
    let change = flag(&cfg, ChangeKind::NewRule, None, None, None);
    let path = store.root.join(&change.session_rel_path);
    let raw = fs::read_to_string(&path).unwrap();
    let status = format!(
        "- [WITHDRAWN | {} | {}] 已撤回 | 来源失效\n## 会话原话",
        change.id, change.created_at
    );
    fs::write(path, raw.replace("## 会话原话", &status)).unwrap();
    store.save_pending(&mut vec![]).unwrap();
    fs::write(store.index_path(), "旧索引").unwrap();
    let files = ["pending.json", "INDEX.md", "state/index_meta.json"];
    let before = files.map(|path| fs::read(store.root.join(path)).unwrap());
    let report = reindex(&store, Mode::Write).unwrap();
    assert_eq!(report.backups.len(), files.len());
    assert_eq!(report.other_differences().len(), 1);
    for (file, bytes) in files.into_iter().zip(before) {
        let backup = report
            .backups
            .iter()
            .find(|b| b.starts_with(&format!("{file}.bak-")))
            .unwrap();
        assert_eq!(fs::read(store.root.join(backup)).unwrap(), bytes);
    }
    assert!(reindex(&store, Mode::Check).unwrap().differences.is_empty());
}

#[test]
fn write_refuses_to_drop_fields_only_pending_json_knows() {
    let tmp = tempfile::tempdir().unwrap();
    let (cfg, store) = fixture(tmp.path());
    let at = Utc.with_ymd_and_hms(2026, 3, 1, 12, 0, 0).unwrap();
    store.append_message("test", "s1", "user", "队列并发 4", at).unwrap();
    let first = flag(&cfg, ChangeKind::NewRule, None, None, Some("4".into()));
    store.append_message("test", "s1", "user", "队列并发改为 8", at).unwrap();
    let second = flag(&cfg, ChangeKind::Conflict, None, None, Some("8".into()));
    // Legacy shape: the chain exists only in pending.json.
    let mut pending = store.load_pending().unwrap();
    for p in &mut pending {
        if p.id == second.id {
            p.supersedes = Some(first.id.clone());
        }
    }
    store.save_pending(&mut pending).unwrap();

    assert!(reindex_with(&store, Mode::Write, false).is_err());
    let kept = store.load_pending().unwrap();
    assert!(kept.iter().any(|p| p.supersedes.as_deref() == Some(first.id.as_str())));

    reindex(&store, Mode::Migrate).unwrap();
    assert!(reindex(&store, Mode::Check).unwrap().differences.is_empty());
    fs::remove_file(store.pending_path()).unwrap();
    reindex(&store, Mode::Write).unwrap();
    let rebuilt = store.load_pending().unwrap();
    assert!(rebuilt.iter().any(|p| p.id == second.id && p.supersedes.as_deref() == Some(first.id.as_str())));
}
