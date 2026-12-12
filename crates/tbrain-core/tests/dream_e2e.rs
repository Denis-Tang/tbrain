use chrono::{TimeZone, Utc};
use serde_json::{json, Value};
use std::fs;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::thread;
use tbrain_core::config::TbrainConfig;
use tbrain_core::dream::{run_dream_all, DreamOptions};
use tbrain_core::flag::{record_flag, FlagRequest};
use tbrain_core::storage::{ChangeKind, ProjectStore};

fn start_mock_openai_server(session_id: String, raw_rel: String, pending_id: String) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();

    thread::spawn(move || {
        let mut step = 0usize;
        for stream in listener.incoming().take(4) {
            let mut stream = stream.unwrap();
            let mut buf = [0u8; 32768];
            let _ = stream.read(&mut buf);

            let reply: Value = match step {
                0 => json!({"choices":[{"message":{
                    "role":"assistant",
                    "content":json!({"clear_pending_ids":[pending_id],"summary":"需要仲裁变更"}).to_string()
                }}]}),
                1 => json!({
                    "choices": [{
                        "message": {
                            "role": "assistant",
                            "content": null,
                            "tool_calls": [{
                                "id": "call_read",
                                "type": "function",
                                "function": {
                                    "name": "read_session",
                                    "arguments": json!({ "session_id": session_id }).to_string()
                                }
                            }]
                        }
                    }]
                }),
                2 => json!({
                    "choices": [{
                        "message": {
                            "role": "assistant",
                            "content": null,
                            "tool_calls": [
                                {
                                    "id": "call_prune",
                                    "type": "function",
                                    "function": {
                                        "name": "apply_prune",
                                        "arguments": json!({
                                            "session_id": session_id,
                                            "deletes": [{
                                                "start_block": "A1",
                                                "end_block": "U2",
                                                "continue_from": "U1",
                                                "reason": "中间试错"
                                            }]
                                        }).to_string()
                                    }
                                },
                                {
                                    "id": "call_rules",
                                    "type": "function",
                                    "function": {
                                        "name": "update_rules_and_index",
                                        "arguments": json!({
                                            "upsert_rules": [{
                                                "id": "R001",
                                                "text": "所有导出任务放宽到 10 分钟，超时仅告警不中断",
                                                "source_ref": format!("{}#U3", raw_rel),
                                                "quote": "10 分钟，超时仅告警"
                                            }],
                                            "session_titles": [{
                                                "session_id": session_id,
                                                "title": "导出超时规则调整"
                                            }]
                                        }).to_string()
                                    }
                                },
                                {
                                    "id": "call_clear",
                                    "type": "function",
                                    "function": {
                                        "name": "clear_pending",
                                        "arguments": json!({ "ids": [pending_id] }).to_string()
                                    }
                                }
                            ]
                        }
                    }]
                }),
                _ => json!({
                    "choices": [{
                        "message": {
                            "role": "assistant",
                            "content": "已完成剪辑、更新长期规则并清空待合并标记。"
                        }
                    }]
                }),
            };
            step += 1;

            let body = serde_json::to_string(&reply).unwrap();
            let http = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = stream.write_all(http.as_bytes());
        }
    });

    format!("http://{}/v1", addr)
}

#[test]
fn built_in_tiny_dreaming_agent_full_closed_loop() {
    let tmp = tempfile::tempdir().unwrap();
    let mut cfg = TbrainConfig::default();
    cfg.memory_root = tmp.path().to_path_buf();
    let proj = cfg.upsert_project("HotelApp".into(), vec![r"D:\HotelApp".into()]);
    let store = ProjectStore::new(&cfg.memory_root, &proj.id, &proj.name);

    let t1 = Utc.with_ymd_and_hms(2026, 12, 6, 10, 0, 0).unwrap();
    let t2 = Utc.with_ymd_and_hms(2026, 12, 6, 10, 1, 0).unwrap();
    let t3 = Utc.with_ymd_and_hms(2026, 12, 6, 10, 2, 0).unwrap();

    store.append_message("antigravity", "s1", "user", "先看下导出模块", t1).unwrap();
    store.append_message("antigravity", "s1", "assistant", "这是一段冗长的报错排查", t1).unwrap();
    store.append_message("antigravity", "s1", "user", "再试一次还是报错", t2).unwrap();
    store.append_message("antigravity", "s1", "user", "定死规矩：导出放宽到 10 分钟，超时仅告警", t3).unwrap();

    let chg = record_flag(
        &cfg,
        FlagRequest {
            project_id: proj.id.clone(),
            kind: ChangeKind::Conflict,
            host_key: Some("antigravity:s1".into()),
            round_override: None,
            target_rule: Some("R001".into()),
            supersedes: None,
            note: Some("放宽到 10 分钟".into()),
        },
    )
    .unwrap();

    let active = store.load_active_state().unwrap();
    let rec = active.by_host_key.get("antigravity:s1").unwrap().clone();

    cfg.llm.base_url = start_mock_openai_server(
        rec.session_id.clone(),
        rec.session_rel_path.clone(),
        chg.id.clone(),
    );
    cfg.llm.model = "mock-dream-model".into();

    let mut progress_events = Vec::new();
    let reports = run_dream_all(
        &cfg,
        &DreamOptions {
            project_id: Some(proj.id.clone()),
            force: true,
            ..Default::default()
        },
        |ev| progress_events.push(ev),
    )
    .unwrap();

    assert_eq!(reports.len(), 1);
    assert_eq!(reports[0].pruned_blocks, 1); // Only A1 pruned; user block U2 is strictly protected
    assert_eq!(reports[0].rules_count, 1);
    assert_eq!(reports[0].pending_cleared, 1);
    assert!(progress_events.iter().any(|e| e.done && e.percent == 100));

    // Verify INDEX.md updated with new rule & title
    let index_md = fs::read_to_string(store.index_path()).unwrap();
    assert!(index_md.contains("所有导出任务放宽到 10 分钟，超时仅告警不中断"));
    assert!(index_md.contains("导出超时规则调整"));

    // Verify raw file untouched & pruned file has deterministic continuation marker
    let raw_md = fs::read_to_string(store.root.join(&rec.session_rel_path)).unwrap();
    assert!(raw_md.contains("这是一段冗长的报错排查"));

    let pruned_rel = rec.session_rel_path.replacen("sessions/", "pruned/", 1);
    let pruned_md = fs::read_to_string(store.root.join(&pruned_rel)).unwrap();
    assert!(pruned_md.contains("> [已省略：A1（共 1 段），接续自 U1]"));
    assert!(pruned_md.contains("再试一次还是报错"));
    assert!(pruned_md.contains("定死规矩：导出放宽到 10 分钟，超时仅告警"));
    assert!(!pruned_md.contains("这是一段冗长的报错排查"));

    // Verify pending queue is completely cleared
    assert!(store.load_pending().unwrap().is_empty());
}
