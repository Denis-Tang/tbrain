use std::fs;
use std::path::Path;
use tbrain_core::config::{ProjectConfig, RolePolicy, TbrainConfig};
use tbrain_core::flag::{record_flag, FlagRequest, FlagStatus};
use tbrain_core::hook::{build_startup_context, extract_event_timestamp, handle_hook};
use tbrain_core::search::{
    list_sessions, read_memory, read_memory_batch, search_memory, ListRequest, ReadRequest,
    ReadBatchItem, SearchRequest, SEARCH_JSON_BUDGET,
};
use tbrain_core::storage::{
    derive_auto_title, is_default_session_title, parse_flexible_timestamp, parse_session_markdown,
    render_session_markdown, ChangeKind, IndexMeta, LongTermRule, PendingChange, ProjectStore,
    PruneRange, RetiredRule, SessionFact, SessionIndexEntry,
};

fn recall_fixture(root: &Path) -> (TbrainConfig, ProjectStore) {
    let project = ProjectConfig {
        id: "recall".into(),
        name: "Recall".into(),
        paths: vec![root.to_string_lossy().into_owned()],
    };
    let memory_root = root.join("memory");
    let store = ProjectStore::new(&memory_root, &project.id, &project.name);
    let cfg = TbrainConfig {
        memory_root,
        projects: vec![project],
        role_policy: RolePolicy {
            ignore_subprocesses: false,
            ..Default::default()
        },
        ..Default::default()
    };
    (cfg, store)
}

fn prompt_hook(cfg: &TbrainConfig, event: &str, session: &str, prompt: &str) -> serde_json::Value {
    handle_hook(
        cfg,
        "pi",
        event,
        &serde_json::json!({
            "cwd": cfg.projects[0].paths[0],
            "session_id": session,
            "timestamp": "2026-12-07T09:00:00Z",
            "prompt": prompt,
        }),
    )
    .unwrap()
}

#[test]
fn search_labels_explicit_ttl_chain_and_fetches_unmatched_tail() {
    let tmp = tempfile::tempdir().unwrap();
    let (cfg, store) = recall_fixture(tmp.path());
    let flag = |session: &str, day: u32, text: &str, supersedes: Option<String>| {
        let at = parse_flexible_timestamp(&format!("2026-03-{day:02}")).unwrap();
        let block = store.append_message("pi", session, "user", text, at).unwrap().unwrap();
        let change = record_flag(&cfg, FlagRequest {
            project_id: cfg.projects[0].id.clone(),
            kind: if supersedes.is_some() { ChangeKind::Conflict } else { ChangeKind::NewRule },
            host_key: format!("pi:{session}"),
            round_override: None,
            target_rule: None,
            supersedes,
            note: None,
        }).unwrap();
        assert_eq!(change.block_id, block.block_id);
        change
    };
    let first = flag("first", 14, "缓存 TTL   为 300s", None);
    let second = flag("second", 17, "缓存 TTL 为 600s", Some(first.id.clone()));
    let current = flag("current", 20, "缓存 TTL 为 120s", Some(second.id.clone()));
    let unrelated = flag("unrelated", 21, "陶艺课程在周六举行", None);

    let search = |query: &str| search_memory(&store, &SearchRequest {
        query: query.into(), mode: "all".into(), ..Default::default()
    }).unwrap();
    let result = search("缓存 TTL");
    assert_eq!(result.hits.len(), 3);
    assert_eq!(result.matched_pending.len(), 3);
    for (change, value) in [(&first, "300s"), (&second, "600s"), (&current, "120s")] {
        let matched = result.matched_pending.iter().find(|p| p.change.id == change.id).unwrap();
        let hit = result.hits.iter().find(|h| h.session_id == change.session_id).unwrap();
        let window = hit.windows.iter().find(|w| w.block_id == change.block_id).unwrap();
        let (status, terminal, prefix) = if change.id == current.id {
            (FlagStatus::Current, None, format!("[CURRENT 现行决定 · {} · 2026-03-20] ", current.id))
        } else {
            (FlagStatus::Superseded, Some(current.id.as_str()), format!(
                "[SUPERSEDED 已被 {} 于 2026-03-20 取代 · 不是现行值] ", current.id
            ))
        };
        assert_eq!(matched.status, status);
        assert_eq!(matched.superseded_by.as_deref(), terminal);
        assert_eq!(matched.quote, format!("缓存 TTL 为 {value}"));
        assert_eq!(matched.source, format!("{}#U1", change.session_rel_path));
        assert_eq!(hit.flag_status, Some(status));
        assert!(window.excerpt.starts_with(&prefix));
        assert!(window.excerpt.contains(value));
    }
    assert!(serde_json::to_vec(&result).unwrap().len() <= SEARCH_JSON_BUDGET);

    let only_old_value = search("300s");
    assert_eq!(only_old_value.hits.len(), 1);
    assert_eq!(only_old_value.matched_pending.len(), 2);
    assert!(only_old_value.matched_pending.iter().any(|pending| {
        pending.change.id == current.id && pending.status == FlagStatus::Current
    }));
    let unrelated_result = search("陶艺");
    assert_eq!(unrelated_result.hits.len(), 1);
    let hit = &unrelated_result.hits[0];
    assert_eq!(hit.session_id, unrelated.session_id);
    assert_eq!(hit.flag_status, None);
    assert!(serde_json::to_value(hit).unwrap().get("flag_status").is_none());
    assert_eq!(hit.windows[0].excerpt, "陶艺课程在周六举行");
    assert_eq!(unrelated_result.matched_pending[0].status, FlagStatus::Current);

    let startup = build_startup_context(&store, &cfg.projects[0], &current.session_id, "pi", "current").unwrap();
    assert!(startup.find(&format!("{}（现行）", current.id)).unwrap()
        < startup.find(&format!("{}（已被 {} 取代，勿用）", second.id, current.id)).unwrap());
    assert!(startup.contains("原话: 缓存 TTL 为 300s"));
    assert!(startup.contains("--op add|supersede|retire"));

    store.append_message(
        "pi", "first", "assistant", "陶器草图已归档", parse_flexible_timestamp("2026-03-14").unwrap(),
    ).unwrap();
    let assistant_result = search_memory(&store, &SearchRequest {
        query: "草图".into(), role: "assistant".into(), ..Default::default()
    }).unwrap();
    let hit = &assistant_result.hits[0];
    assert_eq!(hit.session_id, first.session_id);
    assert_eq!(hit.flag_status, Some(FlagStatus::Superseded));
    assert!(hit.windows[0].excerpt.starts_with("[SUPERSEDED "));
}

#[test]
fn read_batch_preserves_good_result_after_bad_path() {
    let tmp = tempfile::tempdir().unwrap();
    let (_, store) = recall_fixture(tmp.path());
    store.ensure_initialized().unwrap();
    let bad = ReadRequest { target: "../INDEX.md".into(), ..Default::default() };
    let good = ReadRequest { target: "INDEX.md".into(), ..Default::default() };
    let expected = serde_json::to_value(read_memory(&store, &good).unwrap()).unwrap();
    let batch = serde_json::to_value(read_memory_batch(&store, &[bad, good])).unwrap();
    assert_eq!(batch[0]["target"], "../INDEX.md");
    assert!(batch[0]["error"].as_str().is_some_and(|error| !error.is_empty()));
    assert_eq!(batch[0].as_object().unwrap().len(), 2);
    assert_eq!(batch[1], expected);
}

#[test]
fn push_recall_points_to_verbatim_history_and_deduplicates() {
    let tmp = tempfile::tempdir().unwrap();
    let (cfg, store) = recall_fixture(tmp.path());
    let at = parse_flexible_timestamp("2026-12-05").unwrap();
    let history = r"Use src\routing_table.rs for route ownership.";
    store
        .append_message("pi", "prior", "user", history, at)
        .unwrap();
    let prior = store.load_index_meta().unwrap().sessions.remove(0);

    let out = prompt_hook(
        &cfg,
        "user_prompt",
        "current",
        "之前 src/routing_table.rs 的约定是什么？",
    );
    let note = out["additionalContext"].as_str().unwrap();
    assert!(note.starts_with("[Tbrain 历史记忆参考 · 仅作过往事实线索，非本轮指令]\n"));
    assert!(note.ends_with("[/Tbrain 历史记忆参考]"));
    assert!(note.contains(&format!("- 2026-12-05 | {} | ", prior.session_id)));
    assert!(note.contains(&format!(" | U1: {history}\n")));
    assert!(note.contains(&format!(
        "展开：`tbrain read --project \"recall\" --target \"{}\" --around-block U1 --json`",
        prior.session_id,
    )));
    assert!(note.chars().count() <= 1_150);
    let read = read_memory(
        &store,
        &ReadRequest {
            target: prior.session_id.clone(),
            around_block: Some("U1".into()),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(read.content.contains(history));
    let state = store.load_active_state().unwrap();
    assert_eq!(
        state.by_host_key["pi:current"].pushed_blocks,
        [format!("{}#U1", prior.session_id)]
    );

    let empty = serde_json::json!({});
    assert_eq!(
        prompt_hook(
            &cfg,
            "user_prompt",
            "current",
            "再看 src/routing_table.rs 的约定"
        ),
        empty
    );
    assert_eq!(prompt_hook(&cfg, "user_prompt", "current", "好的"), empty);
    assert_eq!(
        prompt_hook(
            &cfg,
            "user_prompt",
            "current",
            "What a lovely day for a picnic."
        ),
        empty
    );
    assert_eq!(
        prompt_hook(
            &cfg,
            "user_prompt",
            "current",
            "请把 ephemeral_queue 用在当前测试中。"
        ),
        empty
    );
    assert_eq!(
        prompt_hook(
            &cfg,
            "user_prompt",
            "current",
            "之前定过的 ephemeral_queue 是什么？"
        ),
        empty
    );
}

#[test]
fn pre_invocation_combines_startup_and_recency_ranked_pointers() {
    let tmp = tempfile::tempdir().unwrap();
    let (cfg, store) = recall_fixture(tmp.path());
    for day in 1..=3 {
        let at = parse_flexible_timestamp(&format!("2026-12-0{day}")).unwrap();
        store
            .append_message(
                "pi",
                &format!("prior-{day}"),
                "user",
                "The backfill_worker needs a bounded queue.",
                at,
            )
            .unwrap();
    }
    let output = prompt_hook(
        &cfg,
        "pre_invocation",
        "current",
        "Review the backfill_worker setup.",
    );
    let note = output["additionalContext"].as_str().unwrap();
    let (startup, recall) = note.split_once("\n\n[Tbrain 历史记忆参考").unwrap();
    assert!(startup.starts_with("[Tbrain 项目记忆"));
    assert!(recall.contains("[/Tbrain 历史记忆参考]"));
    assert_eq!(recall.matches("--around-block U1 --json").count(), 3);
    assert!(recall.find("2026-12-03 |").unwrap() < recall.find("2026-12-02 |").unwrap());
    assert!(recall.find("2026-12-02 |").unwrap() < recall.find("2026-12-01 |").unwrap());
    assert!(recall.chars().count() + "[Tbrain 历史记忆参考".chars().count() <= 1_150);
}

#[test]
fn pre_invocation_skips_startup_already_delivered_by_session_start() {
    // Antigravity runs SessionStart, then PreInvocation for the first message;
    // both reach the model, so the startup note must be injected only once.
    let tmp = tempfile::tempdir().unwrap();
    let (cfg, _store) = recall_fixture(tmp.path());
    let start = prompt_hook(&cfg, "session_start", "agy-1", "");
    assert!(start["additionalContext"].as_str().unwrap().starts_with("[Tbrain 项目记忆"));
    let first = prompt_hook(&cfg, "pre_invocation", "agy-1", "Review the backfill_worker setup.");
    assert_eq!(first, serde_json::json!({}), "startup note injected twice: {first}");
}

#[test]
fn push_recall_requires_rare_terms_in_the_same_window() {
    let tmp = tempfile::tempdir().unwrap();
    let (cfg, store) = recall_fixture(tmp.path());
    let at = parse_flexible_timestamp("2026-12-05").unwrap();
    for i in 0..7 {
        let text = match i {
            0 => "queue_dispatch uses cobalt routing and retention.".to_string(),
            1 => format!(
                "queue_dispatch: mercury {} ledger.",
                "separate material ".repeat(12)
            ),
            _ => "queue_dispatch handles the project rollout.".to_string(),
        };
        store
            .append_message("pi", &format!("prior-{i}"), "user", &text, at)
            .unwrap();
    }
    let empty = serde_json::json!({});
    assert_eq!(
        prompt_hook(
            &cfg,
            "user_prompt",
            "common",
            "Please review the queue_dispatch project."
        ),
        empty
    );
    assert_eq!(
        prompt_hook(
            &cfg,
            "user_prompt",
            "scattered",
            "Remember how we chose the mercury ledger?"
        ),
        empty
    );
    assert_eq!(
        prompt_hook(
            &cfg,
            "user_prompt",
            "two-terms",
            "Please check the cobalt routing."
        ),
        empty
    );
    assert!(prompt_hook(
        &cfg,
        "user_prompt",
        "cued",
        "Remember the cobalt routing setup?"
    )["additionalContext"]
        .as_str()
        .unwrap()
        .contains("cobalt routing"));
    assert!(prompt_hook(
        &cfg,
        "user_prompt",
        "three-terms",
        "Please check cobalt routing and retention."
    )["additionalContext"]
        .as_str()
        .unwrap()
        .contains("cobalt routing and retention"));
}

#[test]
fn push_recall_disabled_in_hook() {
    // Exercise the actual environment switch without mutating the test runner's environment.
    if std::env::var("TBRAIN_DISABLE_PUSH_RECALL").as_deref() != Ok("1") {
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "push_recall_disabled_in_hook", "--nocapture"])
            .env("TBRAIN_DISABLE_PUSH_RECALL", "1")
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stdout)
        );
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let (cfg, store) = recall_fixture(tmp.path());
    let at = parse_flexible_timestamp("2026-12-05").unwrap();
    store
        .append_message(
            "pi",
            "prior",
            "user",
            "Use shard_planner for placement.",
            at,
        )
        .unwrap();
    assert_eq!(
        prompt_hook(
            &cfg,
            "user_prompt",
            "current",
            "Remember the shard_planner setup?"
        ),
        serde_json::json!({}),
    );
    let state = store.load_active_state().unwrap();
    let current = &state.by_host_key["pi:current"];
    assert_eq!(current.last_round, 1);
    assert!(current.pushed_blocks.is_empty());
}

#[test]
fn indexed_entities_do_not_displace_strong_verbatim_hits() {
    let tmp = tempfile::tempdir().unwrap();
    let store = ProjectStore::new(tmp.path(), "test", "Test");
    let at = parse_flexible_timestamp("2026-12-05").unwrap();
    store
        .append_message("pi", "verbatim", "user", "Keep the cobalt window open.", at)
        .unwrap();
    store
        .append_message("pi", "metadata", "user", "Initial notes", at)
        .unwrap();
    let state = store.load_active_state().unwrap();
    let expected = &state.by_host_key["pi:verbatim"].session_id;
    let mut meta = store.load_index_meta().unwrap();
    let metadata = meta
        .sessions
        .iter_mut()
        .find(|entry| &entry.session_id != expected)
        .unwrap();
    metadata.entities = (0..64).map(|i| format!("cobalt_window_{i}")).collect();
    store.write_index_and_meta(&meta).unwrap();
    let result = search_memory(
        &store,
        &SearchRequest {
            query: "cobalt window".into(),
            mode: "all".into(),
            limit: 1,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(result.total_matching_sessions, 2);
    assert_eq!(&result.hits[0].session_id, expected);
    assert_eq!(result.hits[0].windows[0].block_id, "U1");
}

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
        ..Default::default()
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
        topics: Vec::new(),
    });
    entry.entities.push("North Wing".into());
    meta.rules.push(LongTermRule {
        id: "R1".into(),
        text: "Catalogue library sessions".into(),
        source_ref: reference,
        updated_at: at.to_rfc3339(),
        basis: "user_stated".into(),
        quote: None,
        ..Default::default()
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
            supersedes: None,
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
        topics: Vec::new(),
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
    );
    let ReadBatchItem::Success(first) = &batch[0] else {
        panic!("会话应成功读取");
    };
    let ReadBatchItem::Success(second) = &batch[1] else {
        panic!("索引应成功读取");
    };
    assert_eq!(first.content, "核对\n");
    assert_eq!(first.total_chars, full.total_chars);
    assert!(second.content.contains("## 会话目录"));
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
    // Allow for the difference between estimated and serialized hit/envelope metadata.
    const METADATA_ESTIMATE_MARGIN: usize = 800;
    assert!(
        compact_json.len() <= SEARCH_JSON_BUDGET + METADATA_ESTIMATE_MARGIN,
        "compact search JSON exceeded the engine budget plus metadata margin: {} bytes",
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
        topics: Vec::new(),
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

fn write_corpus_session(store: &ProjectStore, index: usize, transcript: &str) -> SessionIndexEntry {
    let session_id = format!("session-{index:03}");
    let date = "2026-01-01";
    let title = format!("Capture {index} with a deliberately long title for coverage");
    let raw_rel_path = format!("sessions/{session_id}.md");
    let raw = format!(
        "# {title}\n\n- session_id: `{session_id}`\n- host: `codex`\n- started_at: `{date}`\n\n## 变更区\n\n## 会话原话\n\n{transcript}\n"
    );
    fs::write(store.root.join(&raw_rel_path), raw).unwrap();
    SessionIndexEntry {
        session_id,
        date: date.into(),
        title,
        raw_rel_path,
        pruned_rel_path: None,
        host: "codex".into(),
        event_at: None,
        recorded_at: None,
        dreamed_at: None,
        key_facts: Vec::new(),
        entities: Vec::new(),
    }
}

#[test]
fn topic_alias_nominates_an_immutable_source_block_before_pagination() {
    let tmp = tempfile::tempdir().unwrap();
    let store = ProjectStore::new(tmp.path(), "pointers", "Pointers");
    store.ensure_initialized().unwrap();
    let mut meta = IndexMeta::default();
    for i in 1..=12 {
        let text = if i == 12 {
            "I joined a weekend ceramics wheel class"
        } else if i <= 3 {
            "I am keeping track of my interests."
        } else {
            "I sent the package."
        };
        meta.sessions.push(write_corpus_session(
            &store,
            i,
            &format!("### U1 [2026-01-01]\n{text}\n"),
        ));
    }
    let entry = &mut meta.sessions[11];
    let expected_id = entry.session_id.clone();
    let fact = SessionFact {
        text: "FAKE_SPOOFED_ASSERTION_999".into(),
        source_ref: format!("{}#U1", entry.raw_rel_path),
        event_date: Some("2025-03-09".into()),
        basis: "user_stated".into(),
        quote: None,
        topics: vec!["hobbies".into()],
    };
    entry.key_facts.push(fact.clone());
    let mut missing = fact.clone();
    missing.source_ref = format!("{}#U99", meta.sessions[4].raw_rel_path);
    meta.sessions[4].key_facts.push(missing);
    meta.sessions[5].key_facts.push(fact);
    store.write_index_and_meta(&meta).unwrap();
    let guard = store.lock().unwrap();
    store
        .merge_topic_aliases(&[("hobbies".into(), vec!["interests".into()])])
        .unwrap();
    drop(guard);

    let request = SearchRequest {
        query: "interests".into(),
        limit: 4,
        ..Default::default()
    };
    let result = search_memory(&store, &request).unwrap();
    assert_eq!(result.total_sessions_scanned, 12);
    assert_eq!(result.total_matching_sessions, 4);
    let hit = result
        .hits
        .iter()
        .find(|hit| hit.session_id == expected_id)
        .unwrap();
    assert_eq!(hit.windows.len(), 1);
    assert_eq!(hit.windows[0].block_id, "U1");
    assert!(hit.windows[0].excerpt.contains("ceramics wheel class"));
    assert!(!hit.windows[0]
        .excerpt
        .contains("FAKE_SPOOFED_ASSERTION_999"));
    assert_eq!(hit.matched_facts[0].text, "FAKE_SPOOFED_ASSERTION_999");

    let union = search_memory(
        &store,
        &SearchRequest {
            query: "interests ceramics 2025-03-09".into(),
            mode: "all".into(),
            ..request.clone()
        },
    )
    .unwrap();
    assert_eq!(union.total_matching_sessions, 1);
    assert_eq!(union.hits[0].session_id, expected_id);
    assert_eq!(
        union.hits[0].windows.len(),
        1,
        "fact and raw U1 candidates must deduplicate"
    );
    assert_eq!(
        search_memory(
            &store,
            &SearchRequest {
                role: "assistant".into(),
                ..request.clone()
            }
        )
        .unwrap()
        .total_matching_sessions,
        0
    );
    assert_eq!(
        search_memory(
            &store,
            &SearchRequest {
                include_facts: false,
                ..request
            }
        )
        .unwrap()
        .total_matching_sessions,
        3
    );
}

#[test]
fn composite_fact_nominates_confirmation_and_expands_proposal() {
    let tmp = tempfile::tempdir().unwrap();
    let store = ProjectStore::new(tmp.path(), "composite", "Composite");
    store.ensure_initialized().unwrap();
    let proposal = format!("{} proposal-tail", "Consider shorter weekends. ".repeat(19));
    let mut entry = write_corpus_session(&store, 1, &format!(
        "### U1 [2026-01-01]\nPlease propose an option.\n\n### A1 [2026-01-01]\n{proposal}\n\n### U2 [2026-01-01]\nI accept this option.\n"
    ));
    entry.key_facts.push(SessionFact {
        text: "Ceramics decision".into(),
        source_ref: format!("{}#A1+U2", entry.raw_rel_path),
        event_date: None,
        basis: "user_ratified".into(),
        quote: None,
        topics: vec!["hobbies".into()],
    });
    store
        .write_index_and_meta(&IndexMeta {
            sessions: vec![entry],
            ..Default::default()
        })
        .unwrap();
    let request = SearchRequest {
        query: "hobbies".into(),
        ..Default::default()
    };
    let result = search_memory(&store, &request).unwrap();
    let window = &result.hits[0].windows[0];
    assert_eq!(window.block_id, "U2");
    assert!(window.excerpt.contains("I accept this option."));
    assert!(window.excerpt.contains("proposal-tail"));
    let user_only = search_memory(
        &store,
        &SearchRequest {
            role: "user".into(),
            ..request
        },
    )
    .unwrap();
    let excerpt = &user_only.hits[0].windows[0].excerpt;
    assert!(excerpt.contains("I accept this option."));
    assert!(!excerpt.contains("Consider shorter weekends."));
}

#[test]
fn lexical_floor_survives_inflated_fact_scores() {
    let tmp = tempfile::tempdir().unwrap();
    let store = ProjectStore::new(tmp.path(), "floor", "Floor");
    store.ensure_initialized().unwrap();
    let mut meta = IndexMeta::default();
    let query = "cobalt amber indigo copper quartz silver";
    for i in 1..=10 {
        let text = if i <= 5 {
            format!(
                "Cobalt was recorded here. {}",
                "background ".repeat(600 + i * 100)
            )
        } else {
            "I filed the receipts.".into()
        };
        let mut entry = write_corpus_session(&store, i, &format!("### U1 [2026-01-01]\n{text}\n"));
        if i > 5 {
            entry.key_facts = (0..10)
                .map(|n| SessionFact {
                    text: format!("{query} {query} article {n}"),
                    source_ref: format!("{}#U1", entry.raw_rel_path),
                    event_date: None,
                    basis: "user_stated".into(),
                    quote: None,
                    topics: Vec::new(),
                })
                .collect();
        }
        meta.sessions.push(entry);
    }
    store.write_index_and_meta(&meta).unwrap();
    let request = SearchRequest {
        query: query.into(),
        limit: 4,
        group_by: "session".into(),
        ..Default::default()
    };
    let raw = search_memory(
        &store,
        &SearchRequest {
            include_facts: false,
            ..request.clone()
        },
    )
    .unwrap();
    let hybrid = search_memory(&store, &request).unwrap();
    assert_eq!(hybrid.total_matching_sessions, 10);
    assert_eq!(hybrid.hits.len(), 4);
    for expected in raw.hits.iter().take(2) {
        let retained = hybrid
            .hits
            .iter()
            .find(|hit| hit.session_id == expected.session_id)
            .unwrap();
        assert_eq!(retained.score, expected.score);
        assert!(retained.windows[0].excerpt.contains("Cobalt"));
    }
    let pointer_hits: Vec<_> = hybrid
        .hits
        .iter()
        .filter(|hit| !hit.matched_facts.is_empty())
        .collect();
    assert!(!pointer_hits.is_empty());
    assert!(pointer_hits.iter().all(|hit| hit.score <= 3.0));
}

#[test]
fn coverage_and_session_grouping_page_through_the_same_ranking() {
    let tmp = tempfile::tempdir().unwrap();
    let store = ProjectStore::new(tmp.path(), "pages", "Pages");
    store.ensure_initialized().unwrap();
    let mut meta = IndexMeta::default();
    for i in 1..=12 {
        meta.sessions.push(write_corpus_session(
            &store,
            i,
            concat!(
                "### U1 [2026-01-01]\nOrchard notes for the planting season.\n\n",
                "### U2 [2026-01-01]\nI updated the orchard plan.\n"
            ),
        ));
    }
    store.write_index_and_meta(&meta).unwrap();
    let request = SearchRequest {
        query: "Orchard".into(),
        limit: 4,
        group_by: "session".into(),
        ..Default::default()
    };
    let first = search_memory(&store, &request).unwrap();
    assert_eq!(
        (first.page, first.hits.len(), first.total_matching_sessions),
        (1, 4, 12)
    );
    assert!(first.has_more);
    assert!(first.coverage_summary.contains("--page 2"));
    assert_eq!(first.unexpanded_sessions.len(), 8);
    for row in &first.unexpanded_sessions {
        assert!(row.title.chars().count() <= 32);
        assert_eq!(row.matched_terms, ["Orchard"]);
        let fields = serde_json::to_value(row).unwrap();
        assert_eq!(fields.as_object().unwrap().len(), 4);
    }
    assert!(serde_json::to_vec(&first).unwrap().len() < 6_000);

    let second = search_memory(
        &store,
        &SearchRequest {
            page: 2,
            ..request.clone()
        },
    )
    .unwrap();
    assert_eq!(
        (
            second.page,
            second.hits.len(),
            second.unexpanded_sessions.len()
        ),
        (2, 4, 4)
    );
    assert!(second.has_more);
    for (first_unexpanded, second_hit) in first.unexpanded_sessions.iter().zip(&second.hits) {
        assert_eq!(first_unexpanded.session_id, second_hit.session_id);
        assert!(first
            .hits
            .iter()
            .all(|hit| hit.session_id != second_hit.session_id));
    }
    assert!(first
        .hits
        .iter()
        .chain(&second.hits)
        .all(|hit| hit.windows.len() == 1));
    let third = search_memory(
        &store,
        &SearchRequest {
            page: 3,
            ..request.clone()
        },
    )
    .unwrap();
    assert_eq!(third.hits.len(), 4);
    assert!(!third.has_more);
    assert!(third.unexpanded_sessions.is_empty());
    let beyond = search_memory(
        &store,
        &SearchRequest {
            page: usize::MAX,
            ..request.clone()
        },
    )
    .unwrap();
    assert!(beyond.hits.is_empty());
    assert!(!beyond.has_more);
    let relevance = search_memory(
        &store,
        &SearchRequest {
            page: 0,
            group_by: "relevance".into(),
            ..request
        },
    )
    .unwrap();
    assert_eq!(relevance.page, 1);
    assert!(relevance.hits.iter().all(|hit| hit.windows.len() == 2));
}

#[test]
fn search_scales_across_mixed_dreamed_and_fresh_sessions() {
    let tmp = tempfile::tempdir().unwrap();
    for size in [5, 50, 500] {
        let store = ProjectStore::new(tmp.path(), &format!("scale-{size}"), "Scale");
        store.ensure_initialized().unwrap();
        let mut meta = IndexMeta::default();
        for i in 1..=size {
            let dreamed = size > 5 && i % 2 == 0;
            let text = if dreamed {
                "I stored the ledger binders."
            } else {
                "I updated the archives."
            };
            let mut entry =
                write_corpus_session(&store, i, &format!("### U1 [2026-01-01]\n{text}\n"));
            if dreamed {
                entry.dreamed_at = Some("2026-01-02".into());
                entry.key_facts.push(SessionFact {
                    text: "Ledger binders were stored".into(),
                    source_ref: format!("{}#U1", entry.raw_rel_path),
                    event_date: None,
                    basis: "user_stated".into(),
                    quote: None,
                    topics: vec!["records".into()],
                });
            }
            meta.sessions.push(entry);
        }
        store.write_index_and_meta(&meta).unwrap();
        let guard = store.lock().unwrap();
        store
            .merge_topic_aliases(&[("records".into(), vec!["archives".into()])])
            .unwrap();
        drop(guard);
        let request = SearchRequest {
            query: "archives".into(),
            limit: 8,
            group_by: "session".into(),
            ..Default::default()
        };
        let result = search_memory(&store, &request).unwrap();
        assert_eq!(result.total_sessions_scanned, size);
        assert_eq!(result.total_matching_sessions, size);
        assert_eq!(result.hits.len(), size.min(8));
        assert!(result
            .hits
            .iter()
            .any(|hit| hit.windows[0].excerpt.contains("I updated the archives.")));
        assert_eq!(
            result.unexpanded_sessions.len(),
            size.saturating_sub(8).min(12)
        );
        assert!(serde_json::to_vec(&result).unwrap().len() < 10_000);
        if size > 5 {
            let last = search_memory(
                &store,
                &SearchRequest {
                    page: size.div_ceil(8),
                    ..request
                },
            )
            .unwrap();
            assert!(!last.has_more);
            assert!(last
                .hits
                .iter()
                .all(|hit| hit.windows[0].excerpt.contains("ledger binders")));
        }
    }
}

#[test]
fn read_tolerates_missing_or_wrong_month_dir_by_unique_session_stem() {
    let tmp = tempfile::tempdir().unwrap();
    let (_, store) = recall_fixture(tmp.path());
    let at = parse_flexible_timestamp("2026-12-05").unwrap();
    store.append_message("pi", "s1", "user", "缓存 TTL 为 300s", at).unwrap();
    let entry = store.load_index_meta().unwrap().sessions.remove(0);
    let real = entry.raw_rel_path.replace('\\', "/");
    let id = entry.session_id.clone();
    assert!(real.starts_with("sessions/") && real.matches('/').count() == 2, "{real}");

    let exact = read_memory(&store, &ReadRequest { target: real.clone(), ..Default::default() }).unwrap();
    for target in [
        format!("sessions/{id}.md"),
        format!("{id}.md"),
        format!("sessions/1999-01/{id}.md"),
        format!("sessions\\{id}.md"),
    ] {
        let got = read_memory(&store, &ReadRequest { target: target.clone(), ..Default::default() })
            .unwrap_or_else(|e| panic!("{target}: {e}"));
        assert_eq!(got.resolved_path, real, "{target}");
        assert_eq!(got.content, exact.content, "{target}");
        assert_eq!(got.view_used, "raw", "{target}");
    }

    let missing = read_memory(&store, &ReadRequest { target: "sessions/nope.md".into(), ..Default::default() })
        .unwrap_err()
        .to_string();
    assert!(missing.contains("找不到"), "{missing}");
    let no_pruned = read_memory(&store, &ReadRequest { target: format!("pruned/{id}.md"), ..Default::default() })
        .unwrap_err()
        .to_string();
    assert!(no_pruned.contains("精简版"), "{no_pruned}");
    // Still rejects traversal and arbitrary nested paths.
    assert!(read_memory(&store, &ReadRequest { target: format!("../{id}.md"), ..Default::default() }).is_err());
    assert!(read_memory(&store, &ReadRequest { target: format!("other/{id}.md"), ..Default::default() }).is_err());
}

#[test]
fn read_stem_fallback_reports_candidates_when_ambiguous() {
    let tmp = tempfile::tempdir().unwrap();
    let (_, store) = recall_fixture(tmp.path());
    let at = parse_flexible_timestamp("2026-12-05").unwrap();
    store.append_message("pi", "s1", "user", "第一条", at).unwrap();
    let mut meta = store.load_index_meta().unwrap();
    let first = meta.sessions[0].clone();
    let stem = first.session_id.clone();
    let mut twin = first.clone();
    twin.session_id = format!("{stem}-legacy");
    twin.raw_rel_path = format!("sessions/2026-11/{stem}.md");
    meta.sessions.push(twin);
    store.write_index_and_meta(&meta).unwrap();

    let err = read_memory(&store, &ReadRequest { target: format!("sessions/{stem}.md"), ..Default::default() })
        .unwrap_err()
        .to_string();
    assert!(err.contains("不唯一"), "{err}");
    assert!(err.contains(&first.raw_rel_path.replace('\\', "/")), "{err}");
    assert!(err.contains(&format!("sessions/2026-11/{stem}.md")), "{err}");
    // An exact session id still resolves without ambiguity.
    let by_id = read_memory(&store, &ReadRequest { target: stem.clone(), ..Default::default() }).unwrap();
    assert_eq!(by_id.resolved_path, first.raw_rel_path.replace('\\', "/"));
}
