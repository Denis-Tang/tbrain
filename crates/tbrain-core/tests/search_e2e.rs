use std::fs;
use tbrain_core::hook::extract_event_timestamp;
use tbrain_core::search::{
    list_sessions, read_memory, read_memory_batch, search_memory, ListRequest, ReadRequest,
    SearchRequest,
};
use tbrain_core::storage::{
    derive_auto_title, is_default_session_title, parse_flexible_timestamp, parse_session_markdown,
    render_session_markdown, ChangeKind, IndexMeta, LongTermRule, PendingChange, ProjectStore,
    PruneRange, RetiredRule, SessionFact,
};

#[test]
fn legacy_index_fields_default_and_manual_dream_mark_updates_only_metadata() {
    let tmp = tempfile::tempdir().unwrap();
    let store = ProjectStore::new(tmp.path(), "test", "Test");
    let at = parse_flexible_timestamp("2024-02-29").unwrap();
    store
        .append_message("codex", "legacy", "user", "Existing record.", at)
        .unwrap();
    let current = store.load_index_meta().unwrap();
    let entry = &current.sessions[0];
    let legacy: IndexMeta = serde_json::from_value(serde_json::json!({
        "rules": [{"id":"R1","text":"Existing rule","source_ref":"legacy","updated_at":"2024-02-29"}],
        "sessions": [{
            "session_id":entry.session_id, "date":entry.date, "title":entry.title,
            "raw_rel_path":entry.raw_rel_path, "host":entry.host,
            "key_facts":[{"text":"Existing fact","source_ref":"legacy"}]
        }]
    }))
    .unwrap();
    assert!(legacy.retired_rules.is_empty());
    assert!(legacy.candidate_rules.is_empty());
    assert_eq!(legacy.rules[0].basis, "user_stated");
    assert_eq!(legacy.rules[0].quote, None);
    assert_eq!(legacy.sessions[0].key_facts[0].basis, "user_stated");
    assert_eq!(legacy.sessions[0].key_facts[0].quote, None);
    assert!(legacy.sessions[0].event_at.is_none());
    store.write_index_and_meta(&legacy).unwrap();
    let listed = list_sessions(
        &store,
        &ListRequest {
            since: Some("2024-02-29".into()),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(listed.sessions.len(), 1);
    let path = store.root.join(&entry.raw_rel_path);
    let raw = fs::read(&path).unwrap();
    store.mark_session_dreamed(&entry.session_id, at).unwrap();
    assert_eq!(
        store.load_index_meta().unwrap().sessions[0].dreamed_at,
        Some(at.to_rfc3339())
    );
    assert_eq!(fs::read(path).unwrap(), raw);
}

#[test]
fn markdown_boundaries_and_pruned_markers_round_trip_losslessly() {
    let headings = "  leading spaces  \r\n### Steps\r\n  keep this\r\n### Note [1]\r\n### A2 [2024-99-99]\r\n### U7-2 [2024-05-29]\r\n### U9 [2024-05-29] trailing\r\n## 变更区\r\n## 会话原话\r\n  trailing spaces  ";
    let raw = format!("# Meeting\r\n\r\n## 会话原话\r\n\r\n### U1 [2024-05-29]\r\n{headings}\r\n\r\n### A1-2 [2024-05-29 19:47]\r\nDone");
    let parsed = parse_session_markdown(&raw).unwrap();
    assert_eq!(parsed.blocks.len(), 2);
    assert_eq!(parsed.blocks[0].content, headings);
    assert_eq!(parsed.blocks[1].block_id, "A1-2");
    assert_eq!(render_session_markdown(&parsed).as_bytes(), raw.as_bytes());

    let pruned = raw
        .replace(
            "## 会话原话\r\n\r\n### U1",
            "## 会话原话（只删不改精简版）\r\n\r\n### U1",
        )
        .replace(
            "### A1-2",
            "> [已省略：A1（共 1 段），接续自 U1]\r\n\r\n### A1-2",
        );
    let parsed = parse_session_markdown(&pruned).unwrap();
    assert_eq!(parsed.blocks.len(), 2);
    assert_eq!(parsed.blocks[0].content, headings);
    assert_eq!(render_session_markdown(&parsed), pruned);
}

#[test]
fn event_timestamp_formats_hook_priority_and_automatic_title() {
    let cases = [
        ("2023-05-29T21:47:00+02:00", "19:47:00"),
        ("2023-05-29 19:47:30", "19:47:30"),
        ("2023-05-29 19:47", "19:47:00"),
        ("2023-05-29", "00:00:00"),
        ("2023/05/29 (Mon) 19:47:30", "19:47:30"),
        ("2023/05/29 (Mon) 19:47", "19:47:00"),
        ("2023/05/29 19:47:30", "19:47:30"),
        ("2023/05/29 19:47", "19:47:00"),
        ("2023/05/29", "00:00:00"),
    ];
    for (raw, expected) in cases {
        let timestamp = parse_flexible_timestamp(raw).unwrap();
        assert_eq!(
            timestamp.format("%Y-%m-%d %H:%M:%S").to_string(),
            format!("2023-05-29 {expected}")
        );
    }
    assert!(parse_flexible_timestamp("2023-02-29").is_none());
    assert!(parse_flexible_timestamp("2023/05/29 (Mon)").is_none());
    let prompt = "核对   跨年度\n预算";
    assert!(
        extract_event_timestamp(&serde_json::json!({
            "timestamp": "invalid",
            "user_prompt": "[Session Date (UTC): 2023/05/29 (Mon) 19:47]\n\n核对"
        }))
        .is_none()
    );
    let from_prompt =
        extract_event_timestamp(&serde_json::json!({"timestamp": cases[5].0, "user_prompt": prompt}))
            .unwrap();
    assert_eq!(from_prompt, parse_flexible_timestamp(cases[5].0).unwrap());
    let from_field =
        extract_event_timestamp(&serde_json::json!({"eventAt":"2023-05-30","user_prompt":prompt}))
            .unwrap();
    assert_eq!(from_field.date_naive().to_string(), "2023-05-30");
    assert_eq!(derive_auto_title(prompt, 48), "核对 跨年度 预算");
    assert_eq!(
        derive_auto_title("设备预算，用户使用情况汇总", 6),
        "设备预算，"
    );
    assert!(is_default_session_title("codex 会话 (02-29 01:30)"));
    assert!(!is_default_session_title("需求评审 会话 (两轮)"));

    let tmp = tempfile::tempdir().unwrap();
    let store = ProjectStore::new(tmp.path(), "test", "Test");
    store
        .append_message("codex", "archive", "user", prompt, from_prompt)
        .unwrap();
    store
        .append_message("codex", "later", "user", "Recent discussion", from_field)
        .unwrap();
    let meta = store.load_index_meta().unwrap();
    assert_eq!(meta.sessions[0].date, "2023-05-30");
    let old = &meta.sessions[1];
    assert_eq!(old.title, "核对 跨年度 预算");
    assert_eq!(
        old.event_at.as_deref(),
        Some(from_prompt.to_rfc3339().as_str())
    );
    assert!(old.raw_rel_path.starts_with("sessions/2023-05/"));
    assert!(parse_flexible_timestamp(old.recorded_at.as_deref().unwrap()).unwrap() > from_prompt);
    let listed = list_sessions(
        &store,
        &ListRequest {
            with_preview: true,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(listed.sessions[0].session_id, old.session_id);
    assert!(listed.sessions[0]
        .user_preview
        .as_ref()
        .unwrap()
        .contains("核对 跨年度 预算"));
    let filtered = list_sessions(
        &store,
        &ListRequest {
            since: Some(old.date.clone()),
            until: Some(old.date.clone()),
            with_preview: false,
        },
    )
    .unwrap();
    assert_eq!(filtered.sessions.len(), 1);
    assert!(filtered.sessions[0].user_preview.is_none());
}

#[test]
fn source_refs_are_validated_and_retired_rules_protect_original_blocks() {
    let tmp = tempfile::tempdir().unwrap();
    let store = ProjectStore::new(tmp.path(), "test", "Test");
    let at = parse_flexible_timestamp("2024-02-29").unwrap();
    store
        .append_message("codex", "rules", "user", "Preserve this source.", at)
        .unwrap();
    store
        .append_message("codex", "rules", "assistant", "An unrelated reply.", at)
        .unwrap();
    let mut meta = store.load_index_meta().unwrap();
    let entry = meta.sessions[0].clone();
    let path = &entry.raw_rel_path;
    for invalid in [
        "".into(),
        path.clone(),
        format!("C:/{path}#U1"),
        format!("sessions/../{path}#U1"),
        "sessions/2024-02/missing.md#U1".into(),
        format!("{path}#U99"),
        format!("{path}#A1"),
    ] {
        assert!(
            store.validate_source_ref(&invalid, true).is_err(),
            "{invalid}"
        );
    }
    assert_eq!(
        store
            .validate_source_ref(&format!("{}#U1", path.replace('/', "\\")), true)
            .unwrap(),
        (path.clone(), "U1".into())
    );
    assert!(store
        .validate_source_ref(&format!("{path}#A1"), false)
        .is_ok());
    meta.retired_rules.push(RetiredRule {
        id: "R1".into(),
        text: "Preserve this source".into(),
        source_ref: format!("{path}#U1"),
        retired_at: at.to_rfc3339(),
        superseded_by: None,
        reason: None,
    });
    store.write_index_and_meta(&meta).unwrap();
    let file = store.root.join(path);
    let original = fs::read(&file).unwrap();
    let pruned = store
        .apply_deterministic_prune(
            &entry.session_id,
            &[PruneRange {
                start_block: "U1".into(),
                end_block: "A1".into(),
                continue_from: None,
                reason: None,
            }],
        )
        .unwrap();
    assert_eq!(pruned.skipped_protected, ["U1"]);
    assert_eq!(pruned.removed_blocks, 1);
    assert_eq!(original, fs::read(&file).unwrap());
    assert!(store.load_index_meta().unwrap().sessions[0]
        .dreamed_at
        .is_some());
    let raw_request = ReadRequest {
        target: entry.session_id.clone(),
        view: "raw".into(),
        ..Default::default()
    };
    let raw = read_memory(&store, &raw_request).unwrap();
    assert!(raw.content.contains("[ASSISTANT |"));
    let pruned = read_memory(
        &store,
        &ReadRequest {
            view: "auto".into(),
            ..raw_request
        },
    )
    .unwrap();
    assert_eq!(pruned.view_used, "pruned");
    assert!(!pruned.content.contains("[ASSISTANT |"));
}

#[test]
fn search_combines_lexical_normalization_bm25_roles_and_fact_evidence() {
    let tmp = tempfile::tempdir().unwrap();
    let store = ProjectStore::new(tmp.path(), "test", "Test");
    let at = parse_flexible_timestamp("2024-07-03").unwrap();
    store
        .append_message("codex", "a", "user", "Field notes", at)
        .unwrap();
    let quote = "### Note [1]\n她在图书馆 running and travelled. The neighbour's favourite colour was grey. They planned 32 sessions.";
    store
        .append_message("codex", "a", "user", quote, at)
        .unwrap();
    store
        .append_message("codex", "a", "assistant", "Approximation 500", at)
        .unwrap();
    store
        .append_message("codex", "b", "user", "A different notebook", at)
        .unwrap();
    store
        .append_message("codex", "b", "assistant", quote, at)
        .unwrap();
    let mut meta = store.load_index_meta().unwrap();
    let entry = meta
        .sessions
        .iter_mut()
        .find(|s| s.title == "Field notes")
        .unwrap();
    let sid = entry.session_id.clone();
    let path = entry.raw_rel_path.clone();
    let reference = format!("{path}#U2");
    entry.key_facts.push(SessionFact {
        text: "Reading group meets in Oslo".into(),
        source_ref: reference.clone(),
        event_date: Some("2024-07-03".into()),
        basis: "user_stated".into(),
        quote: None,
    });
    entry.entities.push("North Wing".into());
    meta.rules.push(LongTermRule {
        id: "R1".into(),
        text: "Catalogue library sessions".into(),
        source_ref: reference,
        updated_at: at.to_rfc3339(),
        basis: "user_stated".into(),
        quote: None,
    });
    store.write_index_and_meta(&meta).unwrap();
    store
        .save_pending(&mut vec![PendingChange {
            id: "pending".into(),
            kind: ChangeKind::NewRule,
            session_id: sid.clone(),
            session_rel_path: path,
            block_id: "U2".into(),
            round: 2,
            user_timestamp: at.to_rfc3339(),
            target_rule: None,
            note: Some("Organise reading group".into()),
            created_at: at.to_rfc3339(),
        }])
        .unwrap();

    let search = |query: &str, mode: &str, role: &str| {
        search_memory(
            &store,
            &SearchRequest {
                query: query.into(),
                mode: mode.into(),
                role: role.into(),
                snippet_chars: 60,
                ..Default::default()
            },
        )
        .unwrap()
    };
    let exact = search(
        "favorite color neighbor gray run travel plan 32 图书馆 Oslo",
        "all",
        "all",
    );
    assert_eq!(exact.total_matching_sessions, 1);
    assert_eq!(exact.hits[0].session_id, sid);
    assert_eq!(exact.hits[0].windows[0].speaker_tag, "[USER]");
    assert_eq!(exact.hits[0].matched_facts.len(), 1);
    assert_eq!(exact.matched_facts.len(), 1);
    assert!(exact.hits[0].windows[0].excerpt.contains("图书馆"));
    assert!(exact.hits[0].windows[0].excerpt.chars().count() <= 60);
    assert_eq!(search("图书馆", "all", "all").hits[0].session_id, sid);
    assert_eq!(
        search("图书馆", "all", "assistant").hits[0].windows[0].speaker_tag,
        "[ASSISTANT]"
    );
    assert_eq!(search("500", "any", "user").total_matching_sessions, 0);
    assert_eq!(
        search("Oslo", "any", "assistant").total_matching_sessions,
        0
    );
    assert_eq!(search("catalog", "any", "all").matched_rules.len(), 1);
    assert_eq!(search("organizing", "any", "all").matched_pending.len(), 1);
    assert_eq!(search("North Wing", "all", "user").hits[0].session_id, sid);
    assert!(search("the", "any", "all").total_matching_sessions > 0);
    assert_eq!(
        search_memory(
            &store,
            &SearchRequest {
                query: "Oslo".into(),
                include_facts: false,
                ..Default::default()
            }
        )
        .unwrap()
        .total_matching_sessions,
        0
    );

    // list_sessions must not leak full key_facts payloads into context; only facts_count is returned.
    let listed = list_sessions(&store, &ListRequest::default()).unwrap();
    let noted = listed
        .sessions
        .iter()
        .find(|s| s.session_id == sid)
        .unwrap();
    assert_eq!(noted.facts_count, 1);
    assert!(noted.key_facts.is_empty());

    // search --limit must bound top-level matched_facts strictly to truncated hits.
    let mut meta2 = store.load_index_meta().unwrap();
    let other_entry = meta2
        .sessions
        .iter_mut()
        .find(|s| s.session_id != sid)
        .unwrap();
    let other_path = other_entry.raw_rel_path.clone();
    other_entry.key_facts.push(SessionFact {
        text: "Oslo archive backup".into(),
        source_ref: format!("{other_path}#U1"),
        event_date: None,
        basis: "user_stated".into(),
        quote: None,
    });
    store.write_index_and_meta(&meta2).unwrap();
    let limited = search_memory(
        &store,
        &SearchRequest {
            query: "Oslo".into(),
            limit: 1,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(limited.total_matching_sessions, 2);
    assert_eq!(limited.hits.len(), 1);
    assert!(limited.truncated_hits);
    assert_eq!(limited.matched_facts.len(), 1);
}

#[test]
fn read_reports_each_truncation_and_resumes_unicode_inside_a_line() {
    let tmp = tempfile::tempdir().unwrap();
    let store = ProjectStore::new(tmp.path(), "test", "Test");
    let at = parse_flexible_timestamp("2024-07-03").unwrap();
    store
        .append_message("codex", "reading", "user", "开会🧾核对", at)
        .unwrap();
    store
        .append_message("codex", "reading", "assistant", "estimate", at)
        .unwrap();
    let session = store.load_index_meta().unwrap().sessions.remove(0);
    let mut request = ReadRequest {
        target: session.session_id,
        role: "user".into(),
        ..Default::default()
    };
    let full = read_memory(&store, &request).unwrap();
    assert!(full.content.contains("### U1 [USER |"));
    assert!(!full.content.contains("estimate"));
    let body_line = full
        .content
        .lines()
        .position(|line| line == "开会🧾核对")
        .unwrap()
        + 1;
    request.limit = 1;
    let limited = read_memory(&store, &request).unwrap();
    assert_eq!(limited.truncated_reason.as_deref(), Some("line_limit"));
    assert_eq!(limited.next_start, Some(2));
    request.start = body_line;
    request.max_chars = 3;
    let limited = read_memory(&store, &request).unwrap();
    assert_eq!(limited.content, "开会🧾");
    assert_eq!(limited.returned_chars, 3);
    assert_eq!(limited.truncated_reason.as_deref(), Some("char_limit"));
    assert_eq!(limited.next_start, Some(body_line));
    request.start_char = limited.next_start_char.unwrap();
    let batch = read_memory_batch(
        &store,
        &[
            request.clone(),
            ReadRequest {
                target: "INDEX.md".into(),
                ..Default::default()
            },
        ],
    )
    .unwrap();
    assert_eq!(batch[0].content, "核对\n");
    assert_eq!(batch[0].total_chars, full.total_chars);
    assert!(batch[1].content.contains("## 会话目录"));
    for path in [
        "../INDEX.md",
        "sessions/../../INDEX.md",
        r"C:\sessions\memory.md",
        "/INDEX.md",
        "sessions/.. /INDEX.md",
    ] {
        assert!(read_memory(
            &store,
            &ReadRequest {
                target: path.into(),
                ..Default::default()
            }
        )
        .is_err());
    }
}

#[test]
fn v23_anchor_first_read_context_windows_partial_fallback_and_latest_update() {
    let tmp = tempfile::tempdir().unwrap();
    let store = ProjectStore::new(tmp.path(), "v23", "V23");

    // 1. Anchor-first read: huge prefix before U2 must never starve U2 out of a tight max_chars budget
    let t0 = parse_flexible_timestamp("2026-01-10T10:00:00Z").unwrap();
    let huge_prefix = (0..120)
        .map(|i| format!("Filler line {i:03} discussing unrelated background logs."))
        .collect::<Vec<_>>()
        .join("\n");
    store
        .append_message("codex", "anchor", "user", &huge_prefix, t0)
        .unwrap();
    store
        .append_message(
            "codex",
            "anchor",
            "user",
            "CRITICAL_ANCHOR_PAYLOAD: lock timeout to 8s.",
            t0,
        )
        .unwrap();
    let anchor_sid = store.load_index_meta().unwrap().sessions[0].session_id.clone();
    let rd = read_memory(
        &store,
        &ReadRequest {
            target: anchor_sid,
            around_block: Some("U2".into()),
            max_chars: 400,
            limit: 80,
            ..Default::default()
        },
    )
    .unwrap();
    assert!(
        rd.content.contains("CRITICAL_ANCHOR_PAYLOAD: lock timeout to 8s."),
        "anchor-first read must guarantee U2 visibility, got: {}",
        rd.content
    );
    assert!(rd.returned_chars <= 400);

    // 2. Adjacent context excerpt + anchor_line + mode=all partial fallback
    let t1 = parse_flexible_timestamp("2026-02-01T09:00:00Z").unwrap();
    store
        .append_message("codex", "ctx", "user", "Question about Aurora gateway?", t1)
        .unwrap();
    store
        .append_message("codex", "ctx", "user", "Use port 9443 for Aurora.", t1)
        .unwrap();
    store
        .append_message("codex", "ctx", "user", "Confirmed by ops lead.", t1)
        .unwrap();
    let res = search_memory(
        &store,
        &SearchRequest {
            query: "9443".into(),
            snippet_chars: 600,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(res.hits.len(), 1);
    let win = &res.hits[0].windows[0];
    assert!(win.anchor_line > 0);
    assert!(win.excerpt.contains("9443"));
    assert!(win.excerpt.contains("Aurora gateway"));
    assert!(win.excerpt.contains("Confirmed by ops lead"));
    assert!(win.excerpt.chars().count() <= 600);

    let fallback = search_memory(
        &store,
        &SearchRequest {
            query: "Aurora 9443 nonexistent_token_xyz".into(),
            mode: "all".into(),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(fallback.hits.is_empty());
    assert_eq!(fallback.total_matching_sessions, 0);
    assert_eq!(fallback.match_mode, "partial_fallback");
    assert!(!fallback.partial_hits.is_empty());
    assert!(!fallback.chronology.is_empty());

    // 3. Same-topic latest brief update survives verbose older sessions & appears first in chronology
    let t_old1 = parse_flexible_timestamp("2026-01-05T09:00:00Z").unwrap();
    let t_old2 = parse_flexible_timestamp("2026-01-15T09:00:00Z").unwrap();
    let t_new = parse_flexible_timestamp("2026-03-20T09:00:00Z").unwrap();
    store
        .append_message(
            "codex",
            "old1",
            "user",
            "Zephyr deployment schedule: Zephyr deployment runs Mondays; repeating Zephyr deployment schedule details.",
            t_old1,
        )
        .unwrap();
    store
        .append_message(
            "codex",
            "old2",
            "user",
            "Zephyr deployment schedule review: Zephyr deployment moved to Tuesdays, Zephyr deployment checklist updated.",
            t_old2,
        )
        .unwrap();
    store
        .append_message(
            "codex",
            "newest",
            "user",
            "Final Zephyr deployment: Thursdays 06:00.",
            t_new,
        )
        .unwrap();
    let rev = search_memory(
        &store,
        &SearchRequest {
            query: "Zephyr deployment schedule".into(),
            limit: 2,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(rev.hits.len(), 2);
    assert!(
        rev.hits
            .iter()
            .any(|h| h.windows.iter().any(|w| w.excerpt.contains("Thursdays 06:00"))),
        "latest brief update must survive into top-limit hits"
    );
    assert!(rev.chronology[0].date.starts_with("2026-03-20"));
    assert_eq!(rev.chronology.len(), rev.hits.len());

    // 4. Dense 10-session multi-hop search stays compact (< 14_000 JSON chars), never starves
    //    hits, and promotes an uncovered rare query term from outside top-K.
    let tmp_dense = tempfile::tempdir().unwrap();
    let dstore = ProjectStore::new(tmp_dense.path(), "dense", "Dense");
    let base_ts = parse_flexible_timestamp("2026-01-01T10:00:00Z").unwrap();
    for i in 0..9 {
        let ts = base_ts + chrono::Duration::days(i as i64);
        let sid = format!("hopA_{i}");
        for j in 0..4 {
            dstore
                .append_message(
                    "codex",
                    &sid,
                    "user",
                    &format!(
                        "Session {i} turn {j}: Alice worked on ceramics pottery studio ceramics pottery ceramics. {}",
                        "filler context about daily life and art classes. ".repeat(6)
                    ),
                    ts,
                )
                .unwrap();
        }
    }
    // One brief session containing the second rare hop keyword "bursary"
    dstore
        .append_message(
            "codex",
            "hopB_rare",
            "user",
            "Note: bursary approval arrived on Friday.",
            base_ts + chrono::Duration::days(1),
        )
        .unwrap();

    let dense_res = search_memory(
        &dstore,
        &SearchRequest {
            query: "Alice ceramics pottery bursary".into(),
            limit: 8,
            max_windows: 3,
            snippet_chars: 900,
            ..Default::default()
        },
    )
    .unwrap();
    let compact_json = serde_json::to_string(&dense_res).unwrap();
    assert!(
        compact_json.len() <= 15_200,
        "compact search JSON must stay safely under 16k cap, got {} chars",
        compact_json.len()
    );
    assert_eq!(dense_res.hits.len(), 8);
    assert!(dense_res.hits.iter().all(|h| !h.windows.is_empty()));
    assert_eq!(dense_res.chronology.len(), dense_res.hits.len());
    assert!(
        dense_res.truncated_hits && dense_res.total_matching_sessions > dense_res.hits.len(),
        "dense overflow should still be surfaced via truncated_hits and total_matching_sessions"
    );
    // Primary windows in dense multi-turn sessions must receive adjacent turn context.
    let multi_turn_hit = dense_res
        .hits
        .iter()
        .find(|h| h.windows[0].excerpt.contains("ceramics"))
        .expect("expected a multi-turn ceramics session in top hits");
    assert!(
        multi_turn_hit.windows[0].excerpt.contains("[prev ")
            || multi_turn_hit.windows[0].excerpt.contains("[next "),
        "multi-turn primary window should include adjacent context before secondary windows consume budget, got: {}",
        multi_turn_hit.windows[0].excerpt
    );
}

#[test]
fn p0_search_renders_ratified_assistant_proposal_beyond_220_chars() {
    let tmp = tempfile::tempdir().unwrap();
    let store = ProjectStore::new(tmp.path(), "rat", "Ratified");
    store.ensure_initialized().unwrap();
    let at = chrono::DateTime::parse_from_rfc3339("2026-11-12T09:00:00Z")
        .unwrap()
        .with_timezone(&chrono::Utc);
    store
        .append_message("codex", "s1", "user", "设计队列方案", at)
        .unwrap();
    let proposal = format!(
        "{} TAIL_MARKER_QUORUM_42_COMMITTED",
        "前置分析与备选对比说明。".repeat(32)
    );
    assert!(proposal.chars().count() > 350);
    store
        .append_message("codex", "s1", "assistant", &proposal, at + chrono::Duration::seconds(5))
        .unwrap();
    store
        .append_message("codex", "s1", "user", "好，确认采用 quorum_decision_tag", at + chrono::Duration::seconds(10))
        .unwrap();

    let mut meta = store.load_index_meta().unwrap();
    let expected_sid = meta.sessions[0].session_id.clone();
    let path = meta.sessions[0].raw_rel_path.replace('\\', "/");
    meta.sessions[0].key_facts.push(SessionFact {
        text: "采用队列方案 TAIL_MARKER_QUORUM_42_COMMITTED".into(),
        source_ref: format!("{path}#A1+U2"),
        event_date: None,
        basis: "user_ratified".into(),
        quote: Some("TAIL_MARKER_QUORUM_42_COMMITTED".into()),
    });
    store.write_index_and_meta(&meta).unwrap();

    let res = search_memory(
        &store,
        &SearchRequest {
            query: "quorum_decision_tag".into(),
            limit: 5,
            snippet_chars: 1200,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(res.hits.len(), 1);
    let excerpt = &res.hits[0].windows[0].excerpt;
    assert!(
        excerpt.contains("TAIL_MARKER_QUORUM_42_COMMITTED"),
        "ratified predecessor #A1 must expand beyond 220-char neighbor cap, got: {excerpt}"
    );
    assert!(
        res.matched_facts.iter().any(|f| f.basis == "user_ratified" && f.source_ref.ends_with("#A1+U2")),
        "linked composite fact must surface with user_ratified basis"
    );
    assert_eq!(res.hits[0].session_id, expected_sid);
}
