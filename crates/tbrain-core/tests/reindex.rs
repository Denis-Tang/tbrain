use chrono::{TimeZone, Utc};
use std::fs;
use tbrain_core::read::{list_sessions, ListRequest};
use tbrain_core::reindex::{reindex, Mode};
use tbrain_core::search::{search_memory, SearchRequest};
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
    store.append_message("codex", "chat", "assistant", "已检查", later).unwrap();

    let mut before = store.load_index_meta().unwrap().sessions;
    assert_eq!(before.len(), 2);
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
    meta.sessions[0].host = "人工修改".into();
    fs::remove_file(store.root.join(&meta.sessions[1].raw_rel_path)).unwrap();
    store.write_index_and_meta(&meta).unwrap();
    let paths = [store.index_path(), store.index_meta_path()];
    let before = paths.each_ref().map(|p| fs::read(p).unwrap());

    let write = reindex(&store, Mode::Write).unwrap();
    // The second session's file is gone: listing it would break every search.
    let gone = meta.sessions.remove(1);
    assert_eq!(write.differences.len(), 2);
    for id in [&missing.session_id, &gone.session_id] {
        assert!(write.differences.iter().any(|d| d.contains(id)));
    }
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

#[test]
fn a_lenient_rebuild_keeps_healthy_sessions_searchable_and_listable() {
    let tmp = tempfile::tempdir().unwrap();
    let store = ProjectStore::new(tmp.path(), "demo", "Demo");
    let at = Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).unwrap();
    let healthy = store.get_or_create_session("pi", "healthy", at).unwrap();
    store
        .append_message("pi", "healthy", "user", "QueueStore request", at)
        .unwrap();
    let corrupt = store.get_or_create_session("pi", "corrupt", at).unwrap();
    let mut stored = store.load_index_meta().unwrap();
    assert_eq!(stored.sessions.len(), 2);
    fs::write(store.root.join(&corrupt.session_rel_path), [0xff, 0xfe]).unwrap();
    let stale = store.root.join("state/index.stale");
    fs::write(&stale, "").unwrap();

    let meta = store.load_index_meta().unwrap();
    assert_eq!(meta.sessions.len(), 1);
    assert_eq!(meta.sessions[0].session_id, healthy.session_id);
    assert_eq!(meta.damaged.len(), 1);
    assert_eq!(
        meta.damaged[0].file,
        corrupt.session_rel_path.replace('\\', "/")
    );
    assert!(meta.damaged[0].whole_file);

    let assert_healthy_session = || {
        let result = search_memory(
            &store,
            &SearchRequest {
                query: "QueueStore".into(),
                vector: "off".into(),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(result.hits.len(), 1);
        assert_eq!(result.hits[0].session_id, healthy.session_id);
        let listed = list_sessions(
            &store,
            &ListRequest {
                with_preview: true,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(listed.sessions.len(), 1);
        assert_eq!(listed.sessions[0].session_id, healthy.session_id);
        assert_eq!(
            listed.sessions[0].user_preview.as_deref(),
            Some("QueueStore request")
        );
    };
    assert_healthy_session();

    // An earlier lenient rebuild could record damage and leave the damaged session indexed.
    stored.damaged = meta.damaged;
    store.write_index_and_meta(&stored).unwrap();
    assert!(!stale.exists());
    assert_eq!(store.load_index_meta().unwrap().damaged, stored.damaged);
    assert_healthy_session();
}
