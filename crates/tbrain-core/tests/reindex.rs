use chrono::{TimeZone, Utc};
use std::fs;
use tbrain_core::reindex::{reindex, Mode};
use tbrain_core::storage::ProjectStore;

#[test]
fn recovers_sessions_without_decisions_from_markdown_alone() {
    let tmp = tempfile::tempdir().unwrap();
    let store = ProjectStore::new(tmp.path(), "demo", "Demo");
    let at = Utc.with_ymd_and_hms(2026, 1, 31, 23, 59, 59).unwrap();
    let later = at + chrono::Duration::minutes(1);
    store.get_or_create_session("pi", "empty", later).unwrap();
    store
        .append_message("codex", "chat", "user", "检查 QueueStore 和 src/lib.rs", at)
        .unwrap();
    let long = format!(
        "queueStore assistant_probe {} omitted_probe",
        "测".repeat(16_000)
    );
    store
        .append_message("codex", "chat", "assistant", &long, later)
        .unwrap();
    for batch in 0..3 {
        let text = (0..30)
            .map(|i| format!("probe_item_{batch}_{i}"))
            .collect::<Vec<_>>()
            .join(" ");
        store
            .append_message("codex", "chat", "assistant", &text, later)
            .unwrap();
    }

    let mut before = store.load_index_meta().unwrap().sessions;
    assert_eq!(before.len(), 2);
    assert_eq!(before[1].entities.len(), 64);
    let index = fs::read(store.index_path()).unwrap();
    fs::remove_file(store.index_path()).unwrap();
    fs::remove_file(store.index_meta_path()).unwrap();
    fs::remove_file(store.active_state_path()).unwrap();

    let check = reindex(&store, Mode::Check).unwrap();
    assert!(check.decisions.is_empty());
    assert!(check.backups.is_empty());
    assert_eq!(check.differences.len(), 2);
    for session in &before {
        assert!(check
            .differences
            .iter()
            .any(|d| d.contains(&session.session_id)));
    }
    assert!(!store.index_path().exists());
    assert!(!store.index_meta_path().exists());
    assert!(!store.root.join(".tbrain.lock").exists());

    let write = reindex(&store, Mode::Write).unwrap();
    assert_eq!(write.differences, check.differences);
    assert!(write.backups.is_empty());
    assert_eq!(fs::read(store.index_path()).unwrap(), index);
    let mut after = store.load_index_meta().unwrap().sessions;
    for session in before.iter_mut().chain(&mut after) {
        session.recorded_at = None;
    }
    assert_eq!(
        serde_json::to_value(after).unwrap(),
        serde_json::to_value(before).unwrap()
    );
}

#[test]
fn fills_only_missing_ids_backs_up_once_and_leaves_existing_entries_intact() {
    let tmp = tempfile::tempdir().unwrap();
    let store = ProjectStore::new(tmp.path(), "demo", "Demo");
    let at = Utc.with_ymd_and_hms(2026, 3, 1, 0, 0, 0).unwrap();
    for i in 0..3 {
        store
            .get_or_create_session("pi", &i.to_string(), at + chrono::Duration::days(i))
            .unwrap();
    }
    let mut meta = store.load_index_meta().unwrap();
    let missing = meta.sessions.pop().unwrap();
    meta.sessions[0].title = "人工标题".into();
    meta.sessions[0].entities.push("ExtraEntity".into());
    fs::remove_file(store.root.join(&meta.sessions[1].raw_rel_path)).unwrap();
    store.write_index_and_meta(&meta).unwrap();
    let paths = [store.index_path(), store.index_meta_path()];
    let before = paths.each_ref().map(|p| fs::read(p).unwrap());

    let write = reindex(&store, Mode::Write).unwrap();
    assert_eq!(write.differences.len(), 1);
    assert!(write.differences[0].contains(&missing.session_id));
    assert_eq!(write.backups.len(), 2);
    for (backup, bytes) in write.backups.iter().zip(before) {
        assert_eq!(fs::read(store.root.join(backup)).unwrap(), bytes);
    }
    let mut sessions = store.load_index_meta().unwrap().sessions;
    assert_eq!(sessions.pop().unwrap().session_id, missing.session_id);
    assert_eq!(
        serde_json::to_value(sessions).unwrap(),
        serde_json::to_value(meta.sessions).unwrap()
    );

    let modified = || {
        paths
            .each_ref()
            .map(|p| fs::metadata(p).unwrap().modified().unwrap())
    };
    let first = modified();
    let again = reindex(&store, Mode::Write).unwrap();
    assert!(again.differences.is_empty());
    assert!(again.backups.is_empty());
    assert_eq!(modified(), first);
}

#[test]
fn recreates_only_missing_markdown_index_even_without_rules() {
    let tmp = tempfile::tempdir().unwrap();
    let store = ProjectStore::new(tmp.path(), "demo", "Demo");
    store
        .get_or_create_session("pi", "chat", Utc::now())
        .unwrap();
    let index = fs::read(store.index_path()).unwrap();
    fs::remove_file(store.index_path()).unwrap();

    let write = reindex(&store, Mode::Write).unwrap();
    assert!(write.differences.is_empty());
    assert_eq!(write.backups.len(), 1);
    assert!(write.backups[0].starts_with("state/index_meta.json.bak-"));
    assert_eq!(fs::read(store.index_path()).unwrap(), index);
}
