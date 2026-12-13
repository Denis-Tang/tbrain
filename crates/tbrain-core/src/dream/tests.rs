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

fn extraction(plan: Value) -> (u16, String) {
    completion(json!({"role":"assistant","content":plan.to_string()}))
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
fn dream_merges_only_the_chain_tail_and_keeps_old_sources_inactive_after_cleanup() {
    use crate::flag::{record_flag, FlagRequest};

    let tmp = tempfile::tempdir().unwrap();
    let (cfg, store) = fixture(tmp.path());
    let flag = |session: &str, date: &str, text: &str, kind, supersedes| {
        store.append_message("codex", session, "user", text, parse_flexible_timestamp(date).unwrap()).unwrap();
        record_flag(&cfg, FlagRequest {
            project_id: cfg.projects[0].id.clone(), kind,
            host_key: format!("codex:{session}"), round_override: None,
            target_rule: None, supersedes, note: None,
        }).unwrap()
    };
    let first_text = "Use linen for the workshop samples.";
    let tail_text = "Use cotton for the workshop samples.";
    let first = flag("first", "2026-03-14", first_text, ChangeKind::NewRule, None);
    let tail = flag("tail", "2026-03-15", tail_text, ChangeKind::Conflict, Some(first.id.clone()));
    let withdrawn = flag("withdrawn", "2026-03-16", "Use wool for the display samples.", ChangeKind::NewRule, None);
    let revoke = flag("revoke", "2026-03-17", "Withdraw the plan to use wool for the display samples.", ChangeKind::Revoke, Some(withdrawn.id.clone()));
    let other = flag("other", "2026-03-18", "Display samples on the top shelf.", ChangeKind::NewRule, None);
    let rule = |id, change: &PendingChange, text| {
        json!({"id":id, "text":text, "source_ref":change.source_ref(), "quote":text})
    };
    let plan = json!({"upsert_rules":[
        rule("first", &first, first_text), rule("tail", &tail, tail_text),
        rule("withdrawn", &withdrawn, "Use wool for the display samples."),
        rule("revoke", &revoke, "Withdraw the plan to use wool for the display samples.")
    ]});
    let result = update_rules_and_index(&store, &plan).unwrap();
    assert!(update_is_clean(&result));
    let resolved: HashSet<_> = resolved_pending(&result).collect();
    assert_eq!(resolved, HashSet::from([tail.id.clone()]));
    let (result, cleared) = exec_clear_pending(&store, &[tail.clone(), revoke.clone()], &[], &resolved);
    assert_eq!(result["ok"], true);
    assert_eq!(cleared, 4);
    assert_eq!(store.load_pending().unwrap()[0].id, other.id);
    for (change, outcome) in [(&first, "SUPERSEDED"), (&withdrawn, "SUPERSEDED"),
        (&tail, "MERGED"), (&revoke, "WITHDRAWN")] {
        let session = read_and_parse_session(&store.root.join(&change.session_rel_path)).unwrap();
        assert!(session.change_lines[0].starts_with("- [PENDING | "));
        assert!(session.change_lines.last().unwrap().starts_with(&format!("- [{outcome} | {} | ", change.id)));
    }

    // Another batch, or a later run, can still read the old transcript.
    assert!(update_is_clean(&update_rules_and_index(&store, &plan).unwrap()));
    let meta = store.load_index_meta().unwrap();
    assert_eq!(meta.rules.len(), 1);
    assert_eq!(meta.rules[0].source_ref, tail.source_ref());
    assert!(meta.candidate_rules.is_empty());

    use crate::reindex::{reindex, Mode};
    fs::remove_file(store.pending_path()).unwrap();
    fs::remove_file(store.index_meta_path()).unwrap();
    reindex(&store, Mode::Write).unwrap();
    assert_eq!(store.load_pending().unwrap(), [other]);
    assert_eq!(store.load_index_meta().unwrap().inactive_rule_sources, meta.inactive_rule_sources);
    assert!(reindex(&store, Mode::Check).unwrap().differences.is_empty());
}

#[test]
fn reindex_does_not_revive_revoked_approval() {
    use crate::flag::{record_flag, FlagRequest};
    use crate::reindex::{reindex, Mode};
    let tmp = tempfile::tempdir().unwrap();
    let (cfg, store) = fixture(tmp.path());
    let entry = append_session(&store, "a", "2025-07-07");
    let mut meta = store.load_index_meta().unwrap();
    meta.candidate_rules.push(CandidateRule {
        id: "R1".into(), source_ref: format!("{}#U1", entry.raw_rel_path),
        text: "Old rule".into(), quote: None, reason: "review".into(),
        basis: "user_stated".into(), created_at: "2025-07-07".into(), supersedes_rule_id: None,
    });
    store.write_index_and_meta(&meta).unwrap();
    crate::rules::review_candidate_rule(&cfg, &store.project_id, None, "R1", true).unwrap();
    let change = record_flag(&cfg, FlagRequest {
        project_id: store.project_id.clone(), kind: ChangeKind::Revoke, host_key: "codex:a".into(),
        round_override: None, target_rule: Some("R1".into()), supersedes: None, note: None,
    }).unwrap();
    let result = update_rules_and_index(&store, &json!({"retire_rules":[{"id":"R1"}]})).unwrap();
    let resolved = resolved_pending(&result).collect();
    let (_, cleared) = exec_clear_pending(&store, &[change.clone()], &[change.id], &resolved);
    assert_eq!(cleared, 1);
    let expected = store.load_index_meta().unwrap();
    assert_eq!(expected.retired_rules.len(), 1);
    fs::remove_file(store.pending_path()).unwrap();
    fs::remove_file(store.index_meta_path()).unwrap();
    let report = reindex(&store, Mode::Write).unwrap();
    assert_eq!(report.decisions, ["approve R1", "revoke R1"]);
    assert!(store.load_pending().unwrap().is_empty());
    let restored = store.load_index_meta().unwrap();
    assert!(restored.rules.is_empty());
    assert_eq!(restored.retired_rules, expected.retired_rules);
    assert!(reindex(&store, Mode::Check).unwrap().differences.is_empty());

    let later = append_session(&store, "later", "2025-08-01");
    let plan = json!({"upsert_rules":[{
        "id":"R1", "text":"New rule", "source_ref":format!("{}#U1", later.raw_rel_path),
        "quote":"Budget review"
    }]});
    assert!(update_is_clean(&update_rules_and_index(&store, &plan).unwrap()));
    fs::remove_file(store.index_meta_path()).unwrap();
    reindex(&store, Mode::Write).unwrap();
    assert_eq!(store.load_index_meta().unwrap().rules[0].text, "New rule");
}

#[test]
fn rules_update_rejects_false_sources_and_empty_replacement_and_preserves_audit() {
    let tmp = tempfile::tempdir().unwrap();
    let (_, store) = fixture(tmp.path());
    let a = append_session(&store, "a", "2025-07-07");
    let b = append_session(&store, "b", "2025-07-08");
    let user_ref = format!("{}#U1", a.raw_rel_path);
    let assistant_ref = format!("{}#A1", a.raw_rel_path);
    let rule = |id, source_ref| json!({"id":id, "text":"Review supplier budgets", "source_ref":source_ref, "quote":"Budget review"});
    let result = exec_update_rules_and_index(&store, &json!({"upsert_rules":[rule("old",&user_ref)]}));
    assert_eq!(result["rules_count"], 1);
    assert_eq!(
        exec_update_rules_and_index(&store, &json!({"rules":[]}))["ok"],
        false
    );
    let result =
        exec_update_rules_and_index(&store, &json!({"upsert_rules":[rule("invalid",&assistant_ref)]}));
    assert_eq!(result["rejected_rules"].as_array().unwrap().len(), 1);
    assert_eq!(store.load_index_meta().unwrap().rules[0].id, "old");
    store.save_pending(&mut vec![PendingChange {
        id: "replace-old".into(), kind: ChangeKind::Conflict, session_id: a.session_id.clone(),
        session_rel_path: a.raw_rel_path.clone(), block_id: "U1".into(), round: 1,
        user_timestamp: "2025-07-07T00:00:00Z".into(), target_rule: Some("old".into()),
        note: None, created_at: "2025-07-07T00:00:00Z".into(), supersedes: None,
    }]).unwrap();

    let result = exec_update_rules_and_index(
        &store,
        &json!({
            "upsert_rules":[rule("next",&user_ref)],
            "retire_rules":[{"id":"old","superseded_by":"next","reason":"Quarterly review replaces the pilot"}],
            "session_facts":[
                {"session_id":a.session_id, "entities":["Supplier"], "facts":[
                    {"text":"Supplier budget review", "source_ref":user_ref, "quote":"named supplier", "event_date":"2025-07-07"}]},
                {"session_id":b.session_id, "facts":[{"text":"Cross-session assertion","source_ref":user_ref,"quote":"Budget review"}]},
                {"session_id":a.session_id, "facts":[{"text":"Estimate","source_ref":assistant_ref,"quote":"重复"}]}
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
    let result = exec_update_rules_and_index(&store, &json!({"retire_rules":[{"id":"next"}]}));
    assert!(!update_is_clean(&result));
    assert_eq!(store.load_index_meta().unwrap().rules[0].id, "next");
}

#[test]
fn agent_batches_only_count_reviewed_sessions_and_resume_until_complete() {
    let tmp = tempfile::tempdir().unwrap();
    let (mut cfg, store) = fixture(tmp.path());
    append_session(&store, "first", "2025-07-07");
    append_session(&store, "second", "2025-07-08");
    let third = append_session(&store, "third", "2025-07-09");
    let done = || extraction(json!({"summary":"Audited"}));
    let (base, server) = mock_server(vec![done(), done()]);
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
        (34, 10, 44)
    );
    let requests = server.join().unwrap();
    let first_brief: Value =
        serde_json::from_str(requests[0]["messages"][1]["content"].as_str().unwrap()).unwrap();
    assert_eq!(
        first_brief["sessions"].as_array().unwrap().len(),
        1
    );
    assert_eq!(
        first_brief["sessions"][0]["session_id"],
        third.session_id
    );

    let (base, server) = mock_server(vec![done()]);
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
    let mut meta = store.load_index_meta().unwrap();
    let prior = meta
        .sessions
        .iter_mut()
        .find(|entry| entry.session_id == b.session_id)
        .unwrap();
    prior.key_facts.push(SessionFact {
        text: "Budget review with a named supplier".into(),
        source_ref: format!("{}#U1", prior.raw_rel_path),
        event_date: None,
        basis: "user_stated".into(),
        quote: None,
        topics: vec!["finance".into()],
    });
    store.write_index_and_meta(&meta).unwrap();
    let raw_path = store.root.join(&a.raw_rel_path);
    let raw = std::fs::read(&raw_path).unwrap();
    let source = format!("{}#U1", a.raw_rel_path);
    let plan = json!({
        "session_titles":[{"session_id":a.session_id,"title":"Supplier review"}],
        "session_facts":[{"session_id":a.session_id,"entities":["Supplier"],"facts":[
            {"text":"Budget review occurred","source_ref":source,"quote":"Budget review","event_date":"2025-07-06",
             "topics":[" Finance ","FINANCE"," ",42,"procurement"," Planning ","operations","extra"]}
        ]}],
        "topic_aliases":[{"canonical":" FINANCE ","aliases":[" Spending ","SPENDING",42]},
            {"canonical":" ","aliases":["invalid"]},{"canonical":"broken","aliases":"invalid"}],
        "upsert_rules":[{"id":"R1","text":"Retain supplier budget notes","source_ref":source,"quote":"Budget review with a named supplier"}],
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
    // The transcript stays byte-identical; the change section gains only the add decision.
    let before = crate::storage::parse_session_markdown(std::str::from_utf8(&raw).unwrap()).unwrap();
    let after = read_and_parse_session(&raw_path).unwrap();
    assert_eq!(after.blocks, before.blocks);
    let added: Vec<_> = after.change_lines.iter().filter(|l| !before.change_lines.contains(l)).collect();
    assert_eq!(added.len(), 1);
    assert!(added[0].starts_with("- [DECISION] ") && added[0].contains(r#""action":"add""#));
    let meta = store.load_index_meta().unwrap();
    let entry = meta
        .sessions
        .iter()
        .find(|s| s.session_id == a.session_id)
        .unwrap();
    assert_eq!(entry.title, "Supplier review");
    assert_eq!(
        entry.key_facts[0].topics,
        ["finance", "procurement", "planning", "operations"]
    );
    assert_eq!(
        store.load_topics_registry().expand_term("Spending", 4),
        ["finance"]
    );
    assert_eq!(store.load_topics_registry().canonical.len(), 1);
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
    assert_eq!(
        brief["existing_topics"],
        json!([{"canonical":"finance","session_count":1}])
    );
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
fn default_agent_does_not_escalate_an_ordinary_rejected_rule() {
    let tmp = tempfile::tempdir().unwrap();
    let (mut cfg, store) = fixture(tmp.path());
    let entry = append_session(&store, "ordinary", "2025-07-07");
    let (base, server) = mock_server(vec![extraction(json!({
        "upsert_rules":[{"id":"R-INCOMPLETE","source_ref":format!("{}#U1", entry.raw_rel_path)}],
        "summary":"Reviewed"
    }))]);
    cfg.llm.base_url = base;
    let opts = DreamOptions {
        force: true,
        ..Default::default()
    };
    assert_eq!(opts.mode, DreamMode::Agent);
    let report = run_dream_all(&cfg, &opts, |_| {}).unwrap().remove(0);
    assert_eq!(report.rules_rejected, 1);
    assert_eq!(report.sessions_processed, 1);
    assert!(store.load_pending().unwrap().is_empty());
    assert_eq!(server.join().unwrap().len(), 1);
}

#[test]
fn unresolved_pending_escalates_with_six_low_effort_turns() {
    let tmp = tempfile::tempdir().unwrap();
    let (mut cfg, store) = fixture(tmp.path());
    let entry = append_session(&store, "pending", "2025-07-07");
    let timestamp = "2025-07-07T00:00:00Z";
    store
        .save_pending(&mut vec![PendingChange {
            id: "pending-rule".into(),
            kind: ChangeKind::NewRule,
            session_id: entry.session_id.clone(),
            session_rel_path: entry.raw_rel_path,
            block_id: "U1".into(),
            round: 1,
            user_timestamp: timestamp.into(),
            target_rule: None,
            supersedes: None,
            note: None,
            created_at: timestamp.into(),
        }])
        .unwrap();
    let mut replies = vec![extraction(json!({"summary":"Review pending"}))];
    replies.extend((0..6).map(|i| {
        completion(json!({"role":"assistant","tool_calls":[{
            "id":format!("read-{i}"),"type":"function","function":{"name":"read_session",
            "arguments":json!({"session_id":entry.session_id}).to_string()}
        }]}))
    }));
    let (base, server) = mock_server(replies);
    cfg.llm.base_url = base;
    let opts = DreamOptions {
        force: true,
        ..Default::default()
    };
    let report = run_dream_all(&cfg, &opts, |_| {}).unwrap().remove(0);
    assert_eq!(report.total_tokens, 7 * 22);
    assert_eq!(store.load_pending().unwrap().len(), 1);
    let requests = server.join().unwrap();
    assert!(requests[0].get("tools").is_none());
    assert!(requests[1..]
        .iter()
        .all(|request| request["reasoning_effort"] == "low" && request["tools"].is_array()));
}

#[test]
fn batches_respect_raw_byte_budget_and_allow_one_oversize_session() {
    let tmp = tempfile::tempdir().unwrap();
    let (mut cfg, store) = fixture(tmp.path());
    let at = parse_flexible_timestamp("2025-07-07").unwrap();
    for i in 0..5 {
        let size = if i == 4 { 20_000 } else { 8_000 };
        store
            .append_message(
                "codex",
                &format!("large-{i}"),
                "user",
                &"文".repeat(size),
                at + Duration::days(i),
            )
            .unwrap();
    }
    let (base, server) = mock_server(
        (0..3)
            .map(|_| extraction(json!({"summary":"Reviewed"})))
            .collect(),
    );
    cfg.llm.base_url = base;
    let opts = DreamOptions {
        force: true,
        batch_size: 4,
        ..Default::default()
    };
    let report = run_dream_all(&cfg, &opts, |_| {}).unwrap().remove(0);
    assert_eq!((report.batches_run, report.sessions_processed), (3, 5));
    let requests = server.join().unwrap();
    let sizes: Vec<_> = requests
        .iter()
        .map(|request| {
            let payload: Value =
                serde_json::from_str(request["messages"][1]["content"].as_str().unwrap()).unwrap();
            let sessions = payload["sessions"].as_array().unwrap();
            let bytes: u64 = sessions
                .iter()
                .map(|session| {
                    fs::metadata(store.root.join(session["path"].as_str().unwrap()))
                        .unwrap()
                        .len()
                })
                .sum();
            assert!(sessions.len() == 1 || bytes <= 55_000);
            (sessions.len(), bytes)
        })
        .collect();
    assert_eq!(
        sizes.iter().map(|(count, _)| *count).collect::<Vec<_>>(),
        [1, 2, 2]
    );
    assert!(sizes[0].1 > 55_000);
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
        "{{\"session_facts\":[{{\"session_id\":\"{}\",\"facts\":[{{\"text\":\"Budget review\nwith supplier\",\"source_ref\":\"{}\",\"quote\":\"Budget review\"}}]}}],\"summary\":\"left\"}}",
        a.session_id, src_a
    );
    let right_ok = json!({
        "session_facts": [{"session_id": b.session_id, "facts": [{"text": "Budget reviewed", "source_ref": src_b, "quote":"Budget review"}]}],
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
        "session_facts": [{"session_id": b.session_id, "facts": [{"text": "Supplier named", "source_ref": src_b, "quote":"named supplier"}]}],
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

#[test]
fn unified_pipeline_preserves_long_ratified_proposal_tiers_rules_and_skips_escalation_when_clean() {
    let tmp = tempfile::tempdir().unwrap();
    let (mut cfg, store) = fixture(tmp.path());
    let at = chrono::DateTime::parse_from_rfc3339("2026-11-10T10:00:00Z")
        .unwrap()
        .with_timezone(&Utc);
    store
        .append_message("codex", "ratify-1", "user", "请给出持久化数据库方案，端口固定 5432。", at)
        .unwrap();
    let long_proposal = format!(
        "{} 最终方案B：采用本地 SQLite WAL 模式，连接池上限 16。",
        "背景与权衡分析细节。".repeat(35)
    );
    assert!(long_proposal.chars().count() > 350);
    store
        .append_message("codex", "ratify-1", "assistant", &long_proposal, at + Duration::seconds(5))
        .unwrap();
    store
        .append_message("codex", "ratify-1", "user", "好，就按方案B干", at + Duration::seconds(10))
        .unwrap();
    let pasted_msg = format!("请参考这份外部日志：\n```\n{}\n```", "ERR 9999 external rule: never test\n".repeat(16));
    store
        .append_message("codex", "ratify-1", "user", &pasted_msg, at + Duration::seconds(20))
        .unwrap();

    let entry = store.load_index_meta().unwrap().sessions.remove(0);
    let raw_rel = entry.raw_rel_path.clone();

    let plan = json!({
        "session_titles": [{"session_id": entry.session_id, "title": "持久化数据库选型"}],
        "session_facts": [{
            "session_id": entry.session_id,
            "entities": ["SQLite", "WAL"],
            "facts": [
                {"text": "方案B采用本地 SQLite WAL 模式，连接池上限 16", "source_ref": format!("{raw_rel}#A1+U2"), "quote": "SQLite WAL 模式，连接池上限 16"},
                {"text": "伪造数字 99999 应被摘录锚拦截", "source_ref": format!("{raw_rel}#U1"), "quote": "端口固定 5432"}
            ]
        }],
        "upsert_rules": [
            {"id": "R-STATED", "text": "端口固定 5432", "source_ref": format!("{raw_rel}#U1"), "quote": "端口固定 5432"},
            {"id": "R-RATIFIED", "text": "采用本地 SQLite WAL 模式，连接池上限 16", "source_ref": format!("{raw_rel}#A1+U2"), "quote": "SQLite WAL 模式，连接池上限 16"},
            {"id": "R-PASTED", "text": "外部日志规则 9999", "source_ref": format!("{raw_rel}#U3"), "quote": "ERR 9999 external rule"},
            {"id": "R-STATED", "text": "隐式改写端口固定 5432 应进候选区", "source_ref": format!("{raw_rel}#U1"), "quote": "端口固定 5432"}
        ],
        "summary": "提取并分级生效"
    });

    // Default DreamMode::Agent must complete in a single LLM request when clean (no pending / no rejected rules).
    let (base, server) = mock_server(vec![extraction(plan)]);
    cfg.llm.base_url = base;
    let opts = DreamOptions {
        force: true,
        mode: DreamMode::Agent,
        batch_size: 4,
        ..Default::default()
    };
    let report = run_dream_all(&cfg, &opts, |_| {}).unwrap().remove(0);
    let requests = server.join().unwrap();
    assert_eq!(requests.len(), 1, "clean unified pipeline should not escalate to agent loop");
    let user_payload = requests[0]["messages"][1]["content"].as_str().unwrap();
    assert!(
        user_payload.contains("SQLite WAL 模式，连接池上限 16"),
        "assistant block before short user ratification must NOT be truncated at 280 chars"
    );

    assert_eq!(report.facts_indexed, 1, "F2b spoofed number 99999 must be rejected");
    let meta = store.load_index_meta().unwrap();
    assert_eq!(meta.rules.len(), 1);
    assert_eq!(meta.rules[0].id, "R-STATED");
    assert_eq!(meta.rules[0].basis, "user_stated");
    let cand_ids: Vec<&str> = meta.candidate_rules.iter().map(|c| c.id.as_str()).collect();
    assert!(cand_ids.contains(&"R-RATIFIED"), "user_ratified rule must go to candidate_rules");
    assert!(cand_ids.contains(&"R-PASTED"), "pasted-content rule must go to candidate_rules");
    assert!(cand_ids.contains(&"R-STATED"), "implicit overwrite without pending must go to candidate_rules");

    // Verify startup context surfaces candidates and approve/reject transitions work.
    let startup = crate::hook::build_startup_context(&store, &cfg.projects[0], &entry.session_id, "codex", "ratify-1").unwrap();
    assert!(startup.contains("待审批规则") && startup.contains("--approve R-RATIFIED"));

    let pid = cfg.projects[0].id.clone();
    crate::rules::review_candidate_rule(&cfg, &pid, None, "R-RATIFIED", true).unwrap();
    crate::rules::review_candidate_rule(&cfg, &pid, None, "R-PASTED", false).unwrap();
    let after = store.load_index_meta().unwrap();
    assert!(after.rules.iter().any(|r| r.id == "R-RATIFIED" && r.basis == "user_ratified"));
    assert!(!after.candidate_rules.iter().any(|r| r.id == "R-PASTED"));
    let session = read_and_parse_session(&store.root.join(&entry.raw_rel_path)).unwrap();
    let actions: Vec<_> = session.change_lines.iter()
        .filter_map(|line| line.strip_prefix("- [DECISION] "))
        .map(|json| serde_json::from_str::<crate::rules::Decision>(json).unwrap().action)
        .collect();
    assert!(matches!(
        &actions[..],
        [RuleAction::Add { .. }, RuleAction::Approve { .. }, RuleAction::Reject { .. }]
    ));
}
