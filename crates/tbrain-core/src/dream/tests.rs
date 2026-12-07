use super::*;
use crate::storage::parse_flexible_timestamp;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::thread;

fn mock_server(replies: Vec<(u16, String)>) -> (String, thread::JoinHandle<Vec<Value>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}/v1", listener.local_addr().unwrap());
    let server = thread::spawn(move || {
        let mut requests = Vec::new();
        for (status, content) in replies {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(std::time::Duration::from_secs(5)))
                .unwrap();
            let mut reader = BufReader::new(&mut stream);
            let mut length = 0;
            loop {
                let mut line = String::new();
                assert_ne!(reader.read_line(&mut line).unwrap(), 0);
                if line == "\r\n" {
                    break;
                }
                if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                    length = value.trim().parse().unwrap();
                }
            }
            let mut body = vec![0; length];
            reader.read_exact(&mut body).unwrap();
            requests.push(serde_json::from_slice(&body).unwrap());
            write!(stream, "HTTP/1.1 {status} Mock\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{content}", content.len()).unwrap();
        }
        requests
    });
    (base, server)
}

fn completion(content: Value) -> (u16, String) {
    (200, json!({"choices":[{"message":content}],"usage":{"prompt_tokens":17,"completion_tokens":5,"total_tokens":22}}).to_string())
}

fn fixture(path: &std::path::Path) -> (TbrainConfig, ProjectStore) {
    let mut cfg = TbrainConfig {
        memory_root: path.join("memory"),
        ..Default::default()
    };
    let project = cfg.upsert_project("Mock".into(), vec![path.to_string_lossy().to_string()]);
    let store = ProjectStore::new(&cfg.memory_root, &project.id, &project.name);
    cfg.llm.model = "Mock".into();
    cfg.llm.timeout_secs = 5;
    (cfg, store)
}

fn append_session(store: &ProjectStore, key: &str, date: &str) -> SessionIndexEntry {
    let at = parse_flexible_timestamp(date).unwrap();
    store
        .append_message(
            "codex",
            key,
            "user",
            &format!(
                "Budget review with a named supplier. {}",
                "明细".repeat(170)
            ),
            at,
        )
        .unwrap();
    store
        .append_message("codex", key, "assistant", &"重复".repeat(170), at)
        .unwrap();
    let rec = store
        .load_active_state()
        .unwrap()
        .by_host_key
        .remove(&format!("codex:{key}"))
        .unwrap();
    store
        .load_index_meta()
        .unwrap()
        .sessions
        .into_iter()
        .find(|s| s.session_id == rec.session_id)
        .unwrap()
}

#[test]
fn rules_update_rejects_false_sources_and_empty_replacement_and_preserves_audit() {
    let tmp = tempfile::tempdir().unwrap();
    let (_, store) = fixture(tmp.path());
    let a = append_session(&store, "a", "2025-07-07");
    let b = append_session(&store, "b", "2025-07-08");
    let user_ref = format!("{}#U1", a.raw_rel_path);
    let assistant_ref = format!("{}#A1", a.raw_rel_path);
    let rule = |id, source_ref| json!({"id":id, "text":"Review budgets quarterly", "source_ref":source_ref});
    let result = exec_update_rules_and_index(&store, &json!({"rules":[rule("old",&user_ref)]}));
    assert_eq!(result["rules_count"], 1);
    assert_eq!(
        exec_update_rules_and_index(&store, &json!({"rules":[]}))["ok"],
        false
    );
    let result =
        exec_update_rules_and_index(&store, &json!({"rules":[rule("invalid",&assistant_ref)]}));
    assert_eq!(result["rejected_rules"].as_array().unwrap().len(), 1);
    assert_eq!(store.load_index_meta().unwrap().rules[0].id, "old");

    let result = exec_update_rules_and_index(
        &store,
        &json!({
            "upsert_rules":[rule("next",&user_ref)],
            "retire_rules":[{"id":"old","superseded_by":"next","reason":"Quarterly review replaces the pilot"}],
            "session_facts":[
                {"session_id":a.session_id, "entities":["Supplier"], "facts":[
                    {"text":"Supplier schedules quarterly reviews", "source_ref":user_ref, "event_date":"2025-07-07"}]},
                {"session_id":b.session_id, "facts":[{"text":"Cross-session assertion","source_ref":user_ref}]},
                {"session_id":a.session_id, "facts":[{"text":"Estimate","source_ref":assistant_ref}]}
            ]
        }),
    );
    assert_eq!(result["facts_indexed"], 1);
    assert_eq!(result["rejected_facts"].as_array().unwrap().len(), 2);
    let meta = store.load_index_meta().unwrap();
    assert_eq!(meta.rules[0].id, "next");
    assert_eq!(meta.retired_rules[0].superseded_by.as_deref(), Some("next"));
    assert_eq!(
        meta.sessions
            .iter()
            .find(|s| s.session_id == a.session_id)
            .unwrap()
            .entities,
        ["Supplier"]
    );
    let result = exec_update_rules_and_index(&store, &json!({"rules":[rule("last",&user_ref)]}));
    assert!(update_is_clean(&result));
    let result = exec_update_rules_and_index(&store, &json!({"rules":[],"allow_clear":true}));
    assert_eq!(result["rules_count"], 0);
    assert_eq!(store.load_index_meta().unwrap().retired_rules.len(), 3);
}

#[test]
fn agent_batches_only_count_reviewed_sessions_and_resume_until_complete() {
    let tmp = tempfile::tempdir().unwrap();
    let (mut cfg, store) = fixture(tmp.path());
    let first = append_session(&store, "first", "2025-07-07");
    let second = append_session(&store, "second", "2025-07-08");
    let third = append_session(&store, "third", "2025-07-09");
    let tool = |id: &str| {
        completion(json!({"role":"assistant","tool_calls":[{
            "id":"read","type":"function","function":{"name":"read_session","arguments":json!({"session_id":id}).to_string()}
        }]}))
    };
    let done = || completion(json!({"role":"assistant","content":"Audited"}));
    let (base, server) = mock_server(vec![
        tool(&third.session_id),
        done(),
        tool(&second.session_id),
        done(),
    ]);
    cfg.llm.base_url = base;
    let opts = DreamOptions {
        force: true,
        batch_size: 1,
        max_batches: 2,
        ..Default::default()
    };
    let reports = run_dream_all(&cfg, &opts, |_| {}).unwrap();
    let r = &reports[0];
    assert_eq!(
        (r.batches_run, r.sessions_processed, r.pruned_blocks),
        (2, 2, 0)
    );
    assert_eq!(
        (r.prompt_tokens, r.completion_tokens, r.total_tokens),
        (68, 20, 88)
    );
    let requests = server.join().unwrap();
    let first_brief: Value =
        serde_json::from_str(requests[0]["messages"][1]["content"].as_str().unwrap()).unwrap();
    assert_eq!(
        first_brief["sessions_to_review"].as_array().unwrap().len(),
        1
    );
    assert_eq!(
        first_brief["sessions_to_review"][0]["session_id"],
        third.session_id
    );

    let (base, server) = mock_server(vec![done()]);
    cfg.llm.base_url = base;
    let r = &run_dream_all(&cfg, &opts, |_| {}).unwrap()[0];
    assert_eq!((r.batches_run, r.sessions_processed), (1, 0));
    server.join().unwrap();
    let (base, server) = mock_server(vec![tool(&first.session_id), done()]);
    cfg.llm.base_url = base;
    assert_eq!(
        run_dream_all(&cfg, &opts, |_| {}).unwrap()[0].sessions_processed,
        1
    );
    server.join().unwrap();
    assert_eq!(
        run_dream_all(&cfg, &opts, |_| {}).unwrap()[0].batches_run,
        0
    );
}

#[test]
fn fast_batch_uses_fenced_plan_and_one_request_with_sources_and_previews() {
    let tmp = tempfile::tempdir().unwrap();
    let (mut cfg, store) = fixture(tmp.path());
    let a = append_session(&store, "a", "2025-07-07");
    let b = append_session(&store, "b", "2025-07-08");
    let raw_path = store.root.join(&a.raw_rel_path);
    let raw = std::fs::read(&raw_path).unwrap();
    let source = format!("{}#U1", a.raw_rel_path);
    let plan = json!({
        "session_titles":[{"session_id":a.session_id,"title":"Supplier review"}],
        "session_facts":[{"session_id":a.session_id,"entities":["Supplier"],"facts":[
            {"text":"Budget review occurred","source_ref":source,"event_date":"2025-07-06"}
        ]}],
        "upsert_rules":[{"id":"R1","text":"Retain source notes","source_ref":source}],
        "retire_rules":[],
        "prunes":[{"session_id":a.session_id,"deletes":[{"start_block":"A1","end_block":"A1","reason":"repetition"}]}],
        "clear_pending_ids":[],"summary":"Reviewed both sessions"
    });
    let fence = "```";
    let (base, server) = mock_server(vec![completion(
        json!({"role":"assistant","content":format!("{fence}json\n{plan}\n{fence}")}),
    )]);
    cfg.llm.base_url = base;
    let opts = DreamOptions {
        force: true,
        mode: DreamMode::FastBatch,
        batch_size: 2,
        ..Default::default()
    };
    let report = run_dream_all(&cfg, &opts, |_| {}).unwrap().remove(0);
    assert_eq!(
        (
            report.batches_run,
            report.sessions_processed,
            report.facts_indexed,
            report.pruned_blocks
        ),
        (1, 2, 1, 1)
    );
    assert_eq!((report.rules_count, report.total_tokens), (1, 22));
    assert_eq!(std::fs::read(raw_path).unwrap(), raw);
    let meta = store.load_index_meta().unwrap();
    let entry = meta
        .sessions
        .iter()
        .find(|s| s.session_id == a.session_id)
        .unwrap();
    assert_eq!(entry.title, "Supplier review");
    assert!(entry.dreamed_at.is_some());
    let unpruned = meta
        .sessions
        .iter()
        .find(|s| s.session_id == b.session_id)
        .unwrap();
    assert!(unpruned.dreamed_at.is_some());
    assert!(unpruned.pruned_rel_path.is_none());
    let requests = server.join().unwrap();
    let brief: Value =
        serde_json::from_str(requests[0]["messages"][1]["content"].as_str().unwrap()).unwrap();
    assert_eq!(brief["sessions"].as_array().unwrap().len(), 2);
    let blocks = &brief["sessions"][0]["blocks"];
    assert!(blocks[0]["content"].as_str().unwrap().chars().count() > 280);
    assert_eq!(blocks[1]["content"].as_str().unwrap().chars().count(), 280);
    assert_eq!(blocks[1]["total_chars"], 340);
    assert_eq!(
        run_dream_all(&cfg, &opts, |_| {}).unwrap()[0].batches_run,
        0
    );
}

#[test]
fn quota_stops_immediately_while_transient_errors_are_retried() {
    use reqwest::StatusCode;
    for marker in [
        "INSUFFICIENT_QUOTA",
        "Quota exceeded",
        "exceeded your current quota",
        "insufficient balance",
        "BILLING",
        "account_deactivated",
        "credit balance",
    ] {
        assert!(quota_exhausted(StatusCode::TOO_MANY_REQUESTS, marker));
    }
    assert!(quota_exhausted(StatusCode::PAYMENT_REQUIRED, ""));
    assert!(!quota_exhausted(
        StatusCode::TOO_MANY_REQUESTS,
        "rate limit"
    ));

    let tmp = tempfile::tempdir().unwrap();
    let (mut cfg, store) = fixture(tmp.path());
    append_session(&store, "quota", "2025-07-07");
    let opts = DreamOptions {
        force: true,
        mode: DreamMode::FastBatch,
        ..Default::default()
    };
    let (base, server) = mock_server(vec![(429, "INSUFFICIENT_QUOTA".into())]);
    cfg.llm.base_url = base;
    let err = run_dream_all(&cfg, &opts, |_| {}).unwrap_err();
    assert!(err.to_string().starts_with("QUOTA_EXHAUSTED:"));
    assert_eq!(server.join().unwrap().len(), 1);
    assert!(store.load_index_meta().unwrap().sessions[0]
        .dreamed_at
        .is_none());

    let (base, server) = mock_server(vec![
        (429, "rate limit".into()),
        (503, "temporary outage".into()),
        completion(json!({"role":"assistant","content":r#"{"summary":"done"}"#})),
    ]);
    cfg.llm.base_url = base;
    let report = run_dream_all(&cfg, &opts, |_| {}).unwrap().remove(0);
    assert_eq!(report.total_tokens, 22);
    assert_eq!(server.join().unwrap().len(), 3);
}

#[test]
fn fast_batch_retries_empty_escapes_control_chars_and_splits_on_bad_json() {
    let tmp = tempfile::tempdir().unwrap();
    let (mut cfg, store) = fixture(tmp.path());
    let a = append_session(&store, "a", "2025-07-07");
    let b = append_session(&store, "b", "2025-07-08");
    let src_a = format!("{}#U1", a.raw_rel_path);
    let src_b = format!("{}#U1", b.raw_rel_path);
    let left_raw_newline = format!(
        "{{\"session_facts\":[{{\"session_id\":\"{}\",\"facts\":[{{\"text\":\"line1\nline2\",\"source_ref\":\"{}\"}}]}}],\"summary\":\"left\"}}",
        a.session_id, src_a
    );
    let right_ok = json!({
        "session_facts": [{"session_id": b.session_id, "facts": [{"text": "right fact", "source_ref": src_b}]}],
        "summary": "right"
    })
    .to_string();
    // 2-session batch fails JSON twice -> splits into [b] and [a] (newest-first order: b then a, or check order).
    // Empty content on split retry is retried inside DreamClient::complete.
    let (base, server) = mock_server(vec![
        completion(json!({"role":"assistant","content":"{\"truncated\":"})),
        completion(json!({"role":"assistant","content":"still broken"})),
        completion(json!({"role":"assistant","content":""})),
        completion(json!({"role":"assistant","content": right_ok})),
        completion(json!({"role":"assistant","content": left_raw_newline})),
    ]);
    cfg.llm.base_url = base;
    let opts = DreamOptions {
        force: true,
        mode: DreamMode::FastBatch,
        batch_size: 2,
        ..Default::default()
    };
    let report = run_dream_all(&cfg, &opts, |_| {}).unwrap().remove(0);
    assert_eq!(report.sessions_processed, 2);
    assert_eq!(report.facts_indexed, 2);
    assert_eq!(server.join().unwrap().len(), 5);
}

#[test]
fn fast_batch_isolates_and_skips_content_filtered_session_without_blocking_peers() {
    let tmp = tempfile::tempdir().unwrap();
    let (mut cfg, store) = fixture(tmp.path());
    let a = append_session(&store, "a", "2025-07-07");
    let b = append_session(&store, "b", "2025-07-08");
    let src_b = format!("{}#U1", b.raw_rel_path);
    let filtered = || {
        (
            200,
            json!({"choices":[{"finish_reason":"content_filter","message":{"role":"assistant","content":""}}],"usage":{"prompt_tokens":10,"completion_tokens":0,"total_tokens":10}}).to_string(),
        )
    };
    let ok_b = json!({
        "session_facts": [{"session_id": b.session_id, "facts": [{"text": "benign fact", "source_ref": src_b}]}],
        "summary": "ok"
    })
    .to_string();
    // Batch [b, a] hits content_filter -> splits into [b] (succeeds) and [a] (skipped safely).
    let (base, server) = mock_server(vec![
        filtered(),
        completion(json!({"role":"assistant","content": ok_b})),
        filtered(),
    ]);
    cfg.llm.base_url = base;
    let opts = DreamOptions {
        force: true,
        mode: DreamMode::FastBatch,
        batch_size: 2,
        ..Default::default()
    };
    let report = run_dream_all(&cfg, &opts, |_| {}).unwrap().remove(0);
    assert_eq!(report.facts_indexed, 1);
    assert_eq!(report.skipped_filtered, 1);
    assert_eq!(report.sessions_processed, 2);
    assert!(store.root.join(&a.raw_rel_path).exists());
    assert_eq!(server.join().unwrap().len(), 3);
}
