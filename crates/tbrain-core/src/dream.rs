use crate::config::{LlmConfig, ProjectConfig, TbrainConfig};
use crate::rules::{load_hardening_suggestions, save_hardening_suggestions, HardeningSuggestion};
use crate::storage::{
    read_and_parse_session, LongTermRule, ProjectStore, PruneRange,
};
use anyhow::{anyhow, Context, Result};
use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DreamProgressEvent {
    pub stage: String,
    pub percent: u8,
    pub project_id: String,
    pub project_name: String,
    pub message: String,
    pub done: bool,
    #[serde(default)]
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DreamProjectReport {
    pub project_id: String,
    pub project_name: String,
    pub sessions_processed: usize,
    pub pruned_blocks: usize,
    pub rules_count: usize,
    pub pending_cleared: usize,
    pub skipped_active: usize,
    pub summary: String,
}

#[derive(Debug, Clone)]
pub struct DreamOptions {
    pub project_id: Option<String>,
    pub force: bool,
    pub cancel: Arc<AtomicBool>,
}

impl Default for DreamOptions {
    fn default() -> Self {
        Self {
            project_id: None,
            force: false,
            cancel: Arc::new(AtomicBool::new(false)),
        }
    }
}

const TINY_AGENT_SYSTEM_PROMPT: &str = r#"你是 Tbrain 内置的极简记忆整理代理（Dreaming Agent）。你只能使用给定的 5 个工具，严禁擅自发挥，且绝不触碰用户的 Git 工作区。

严格遵守以下铁律：
1. **只删不改**：你永远不能改写任何会话原话。精简会话时，只能调用 `apply_prune` 提交要删除的冗余区间（重复啰嗦、大段报错、无效来回试错），程序会在独立的精简阅读版上物理删除并自动插入接续标记。凡是带有规则出处或变更标记的受保护块，绝不删除。
2. **唯一允许重写的地方**：只有通过 `update_rules_and_index` 更新总目录顶部的《长期规则》（简短几句话，必须带 `source_ref` 如 `sessions/2026-12/xxx.md#U3`）和会话简短标题。
3. **推动文字规则升级为硬门禁**：若发现某条长期规则反复出现或具备明确可观察的失败条件，可调用 `suggest_hardening` 在本机记录一条待加固建议（供白天开发 Agent 走正常 Git 流程补进 `.tbrain/contract.toml`）。
4. **最新优先仲裁**：处理未合并变更（pending）时，严格按 `user_timestamp` 最靠近现在的那一条为准；被推翻的旧规则从置顶《长期规则》中移除或替换。
5. **收尾销账**：确认规则更新完成后，调用 `clear_pending` 清空已处理的变更 ID。完成后输出一句简短中文总结即可。"#;

pub fn test_llm_connection(llm: &LlmConfig) -> Result<String> {
    if llm.base_url.trim().is_empty() || llm.model.trim().is_empty() {
        return Err(anyhow!("请先配置模型地址（base_url）和模型名称（model）"));
    }
    let url = format!("{}/chat/completions", llm.base_url.trim_end_matches('/'));
    let client = reqwest::blocking::Client::builder()
        .timeout(std::time::Duration::from_secs(llm.timeout_secs.min(30)))
        .build()?;
    let mut req = client.post(&url).json(&json!({
        "model": llm.model,
        "messages": [{"role": "user", "content": "回复 OK"}],
        "max_tokens": 16,
        "temperature": 0
    }));
    if !llm.api_key.trim().is_empty() {
        req = req.bearer_auth(llm.api_key.trim());
    }
    let resp = req.send().with_context(|| format!("连接模型接口失败: {}", url))?;
    let status = resp.status();
    let body = resp.text()?;
    if !status.is_success() {
        return Err(anyhow!("模型接口返回错误 {}: {}", status, body));
    }
    Ok(format!("连接成功（{} / {}）", llm.model, status))
}

pub fn run_dream_all<F>(
    cfg: &TbrainConfig,
    opts: &DreamOptions,
    mut on_progress: F,
) -> Result<Vec<DreamProjectReport>>
where
    F: FnMut(DreamProgressEvent),
{
    let targets: Vec<&ProjectConfig> = match &opts.project_id {
        Some(pid) => cfg
            .projects
            .iter()
            .filter(|p| p.id == *pid || p.name.eq_ignore_ascii_case(pid))
            .collect(),
        None => cfg.projects.iter().collect(),
    };

    if targets.is_empty() {
        on_progress(DreamProgressEvent {
            stage: "done".into(),
            percent: 100,
            project_id: String::new(),
            project_name: String::new(),
            message: "没有需要整理的项目".into(),
            done: true,
            error: None,
        });
        return Ok(Vec::new());
    }

    let mut reports = Vec::new();
    let total = targets.len();
    for (idx, proj) in targets.iter().enumerate() {
        if opts.cancel.load(Ordering::Relaxed) {
            on_progress(DreamProgressEvent {
                stage: "cancelled".into(),
                percent: 100,
                project_id: proj.id.clone(),
                project_name: proj.name.clone(),
                message: "已由用户取消整理".into(),
                done: true,
                error: Some("cancelled".into()),
            });
            break;
        }
        let base_pct = ((idx * 100) / total) as u8;
        let report = run_dream_project(cfg, proj, opts, base_pct, total, &mut on_progress)?;
        reports.push(report);
    }

    on_progress(DreamProgressEvent {
        stage: "done".into(),
        percent: 100,
        project_id: String::new(),
        project_name: String::new(),
        message: format!("全部整理完成，共处理 {} 个项目", reports.len()),
        done: true,
        error: None,
    });
    Ok(reports)
}

fn run_dream_project<F>(
    cfg: &TbrainConfig,
    proj: &ProjectConfig,
    opts: &DreamOptions,
    base_pct: u8,
    total_projects: usize,
    on_progress: &mut F,
) -> Result<DreamProjectReport>
where
    F: FnMut(DreamProgressEvent),
{
    let store = ProjectStore::new(&cfg.memory_root, &proj.id, &proj.name);
    let _guard = store.lock()?;
    store.ensure_initialized()?;

    let emit = |on_p: &mut F, offset: u8, stage: &str, msg: String| {
        let span = 100u32 / (total_projects.max(1) as u32);
        let pct = ((base_pct as u32) + (span * (offset as u32)) / 100).min(99) as u8;
        on_p(DreamProgressEvent {
            stage: stage.into(),
            percent: pct,
            project_id: proj.id.clone(),
            project_name: proj.name.clone(),
            message: msg,
            done: false,
            error: None,
        });
    };

    emit(
        on_progress,
        10,
        "scan",
        format!("[{}] 正在扫描待合并变更与未剪辑会话...", proj.name),
    );

    let meta = store.load_index_meta()?;
    let pending = store.load_pending()?;
    let active = store.load_active_state()?;
    let grace = Duration::minutes(cfg.dream_schedule.active_session_grace_mins as i64);
    let now = Utc::now();

    let mut candidate_sessions = Vec::new();
    let mut skipped_active = 0usize;

    for s in &meta.sessions {
        let has_pending = pending.iter().any(|p| p.session_id == s.session_id);
        let needs_prune = s.pruned_rel_path.is_none();
        if !has_pending && !needs_prune {
            continue;
        }
        // Skip very recently active sessions unless force=true
        if !opts.force {
            let is_active = active.by_host_key.values().any(|rec| {
                rec.session_id == s.session_id
                    && DateTime::parse_from_rfc3339(&rec.last_activity_at)
                        .map(|t| now.signed_duration_since(t.with_timezone(&Utc)) < grace)
                        .unwrap_or(false)
            });
            if is_active {
                skipped_active += 1;
                continue;
            }
        }
        candidate_sessions.push(s.clone());
    }

    if candidate_sessions.is_empty() && pending.is_empty() {
        emit(
            on_progress,
            95,
            "skip",
            format!("[{}] 没有待整理的新会话或变更", proj.name),
        );
        return Ok(DreamProjectReport {
            project_id: proj.id.clone(),
            project_name: proj.name.clone(),
            sessions_processed: 0,
            pruned_blocks: 0,
            rules_count: meta.rules.len(),
            pending_cleared: 0,
            skipped_active,
            summary: "无待整理项".into(),
        });
    }

    if cfg.llm.base_url.trim().is_empty() || cfg.llm.model.trim().is_empty() {
        return Err(anyhow!("尚未配置 Dreaming 模型（请在设置中填写 base_url 与 model）"));
    }

    emit(
        on_progress,
        25,
        "agent_start",
        format!(
            "[{}] 启动内置微代理（{}），待处理 {} 份会话 / {} 条变更...",
            proj.name,
            cfg.llm.model,
            candidate_sessions.len(),
            pending.len()
        ),
    );

    let tools = build_tiny_agent_tools();
    let user_brief = json!({
        "project": proj.name,
        "current_rules": meta.rules,
        "pending_changes_newest_first": pending,
        "sessions_to_review": candidate_sessions.iter().map(|s| json!({
            "session_id": s.session_id,
            "date": s.date,
            "title": s.title,
            "raw_rel_path": s.raw_rel_path
        })).collect::<Vec<_>>()
    });

    let mut messages = vec![
        json!({ "role": "system", "content": TINY_AGENT_SYSTEM_PROMPT }),
        json!({
            "role": "user",
            "content": format!(
                "请整理以下项目的待处理会话与变更：\n```json\n{}\n```",
                serde_json::to_string_pretty(&user_brief)?
            )
        }),
    ];

    let client = reqwest::blocking::Client::builder()
        .timeout(std::time::Duration::from_secs(cfg.llm.timeout_secs.max(30)))
        .build()?;
    let url = format!("{}/chat/completions", cfg.llm.base_url.trim_end_matches('/'));

    let mut pruned_blocks_total = 0usize;
    let mut pending_cleared_total = 0usize;
    let mut final_summary = String::from("整理完成");

    // Bounded tiny-agent loop (max 12 tool turns so it can never runaway)
    for step in 0..12 {
        if opts.cancel.load(Ordering::Relaxed) {
            return Err(anyhow!("已取消"));
        }
        let step_pct = (30 + step * 5).min(90) as u8;
        emit(
            on_progress,
            step_pct,
            "agent_step",
            format!("[{}] 微代理推理中（第 {} 步）...", proj.name, step + 1),
        );

        let mut req = client.post(&url).json(&json!({
            "model": cfg.llm.model,
            "messages": messages,
            "tools": tools,
            "tool_choice": "auto",
            "temperature": 0
        }));
        if !cfg.llm.api_key.trim().is_empty() {
            req = req.bearer_auth(cfg.llm.api_key.trim());
        }
        let resp = req
            .send()
            .with_context(|| format!("调用 Dreaming 模型失败: {}", url))?;
        let status = resp.status();
        let body: Value = resp.json().context("解析模型返回 JSON 失败")?;
        if !status.is_success() {
            return Err(anyhow!("模型返回错误 {}: {}", status, body));
        }

        let Some(choice_msg) = body.pointer("/choices/0/message") else {
            return Err(anyhow!("模型返回缺少 message 字段"));
        };
        messages.push(choice_msg.clone());

        let tool_calls = choice_msg
            .get("tool_calls")
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default();

        if tool_calls.is_empty() {
            if let Some(txt) = choice_msg.get("content").and_then(|v| v.as_str()) {
                if !txt.trim().is_empty() {
                    final_summary = txt.trim().to_string();
                }
            }
            break;
        }

        for tc in tool_calls {
            let tc_id = tc.get("id").and_then(|v| v.as_str()).unwrap_or("call_1");
            let fn_name = tc
                .pointer("/function/name")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let args_str = tc
                .pointer("/function/arguments")
                .and_then(|v| v.as_str())
                .unwrap_or("{}");
            let args: Value = serde_json::from_str(args_str).unwrap_or_else(|_| json!({}));

            let tool_output = match fn_name {
                "read_session" => {
                    let sid = args.get("session_id").and_then(|v| v.as_str()).unwrap_or("");
                    emit(
                        on_progress,
                        step_pct,
                        "read_session",
                        format!("[{}] 读取会话原稿 {}...", proj.name, sid),
                    );
                    exec_read_session(&store, sid)
                }
                "apply_prune" => {
                    let sid = args.get("session_id").and_then(|v| v.as_str()).unwrap_or("");
                    emit(
                        on_progress,
                        step_pct,
                        "apply_prune",
                        format!("[{}] 对 {} 执行只删不改剪辑...", proj.name, sid),
                    );
                    let ranges: Vec<PruneRange> = args
                        .get("deletes")
                        .cloned()
                        .and_then(|v| serde_json::from_value(v).ok())
                        .unwrap_or_default();
                    match store.apply_deterministic_prune(sid, &ranges) {
                        Ok(res) => {
                            pruned_blocks_total += res.removed_blocks;
                            json!({ "ok": true, "result": res })
                        }
                        Err(e) => json!({ "ok": false, "error": e.to_string() }),
                    }
                }
                "update_rules_and_index" => {
                    emit(
                        on_progress,
                        step_pct,
                        "update_rules",
                        format!("[{}] 更新置顶《长期规则》与总目录索引...", proj.name),
                    );
                    exec_update_rules_and_index(&store, &args)
                }
                "clear_pending" => {
                    emit(
                        on_progress,
                        step_pct,
                        "clear_pending",
                        format!("[{}] 清理已合并的待处理标记...", proj.name),
                    );
                    let ids: Vec<String> = args
                        .get("ids")
                        .cloned()
                        .and_then(|v| serde_json::from_value(v).ok())
                        .unwrap_or_default();
                    let (out, cleared) = exec_clear_pending(&store, &ids);
                    pending_cleared_total += cleared;
                    out
                }
                "suggest_hardening" => {
                    emit(
                        on_progress,
                        step_pct,
                        "suggest_hardening",
                        format!("[{}] 生成文字规则升级为硬门禁的本机建议...", proj.name),
                    );
                    exec_suggest_hardening(&store, &args)
                }
                other => json!({ "ok": false, "error": format!("未授权的工具: {}", other) }),
            };

            messages.push(json!({
                "role": "tool",
                "tool_call_id": tc_id,
                "content": serde_json::to_string(&tool_output)?
            }));
        }
    }

    let final_meta = store.load_index_meta()?;
    emit(
        on_progress,
        98,
        "project_done",
        format!(
            "[{}] 完成：剪辑 {} 段，当前长期规则 {} 条，清理变更 {} 条",
            proj.name,
            pruned_blocks_total,
            final_meta.rules.len(),
            pending_cleared_total
        ),
    );

    Ok(DreamProjectReport {
        project_id: proj.id.clone(),
        project_name: proj.name.clone(),
        sessions_processed: candidate_sessions.len(),
        pruned_blocks: pruned_blocks_total,
        rules_count: final_meta.rules.len(),
        pending_cleared: pending_cleared_total,
        skipped_active,
        summary: final_summary,
    })
}

fn exec_read_session(store: &ProjectStore, session_id: &str) -> Value {
    let Ok(meta) = store.load_index_meta() else {
        return json!({ "ok": false, "error": "读取索引失败" });
    };
    let Some(entry) = meta.sessions.iter().find(|s| s.session_id == session_id) else {
        return json!({ "ok": false, "error": format!("找不到会话 {}", session_id) });
    };
    let abs = store.root.join(&entry.raw_rel_path);
    match read_and_parse_session(&abs) {
        Ok(parsed) => {
            let protected: Vec<String> = store
                .protected_blocks_for_session(session_id)
                .unwrap_or_default()
                .into_iter()
                .collect();
            json!({
                "ok": true,
                "session_id": parsed.session_id,
                "raw_rel_path": entry.raw_rel_path,
                "change_lines": parsed.change_lines,
                "protected_blocks": protected,
                "blocks": parsed.blocks
            })
        }
        Err(e) => json!({ "ok": false, "error": e.to_string() }),
    }
}

fn exec_update_rules_and_index(store: &ProjectStore, args: &Value) -> Value {
    let Ok(mut meta) = store.load_index_meta() else {
        return json!({ "ok": false, "error": "读取索引失败" });
    };
    let now = Utc::now().format("%Y-%m-%d").to_string();

    if let Some(rules_arr) = args.get("rules").and_then(|v| v.as_array()) {
        let mut new_rules = Vec::new();
        for (i, item) in rules_arr.iter().enumerate() {
            let id = item
                .get("id")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string())
                .unwrap_or_else(|| format!("R{:03}", i + 1));
            let text = item
                .get("text")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim()
                .to_string();
            let source_ref = item
                .get("source_ref")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim()
                .to_string();
            if !text.is_empty() {
                new_rules.push(LongTermRule {
                    id,
                    text,
                    source_ref,
                    updated_at: now.clone(),
                });
            }
        }
        meta.rules = new_rules;
    }

    if let Some(titles_arr) = args.get("session_titles").and_then(|v| v.as_array()) {
        for item in titles_arr {
            let sid = item.get("session_id").and_then(|v| v.as_str()).unwrap_or("");
            let title = item
                .get("title")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim();
            if !sid.is_empty() && !title.is_empty() {
                if let Some(s) = meta.sessions.iter_mut().find(|s| s.session_id == sid) {
                    s.title = title.to_string();
                }
            }
        }
    }

    match store.write_index_and_meta(&meta) {
        Ok(()) => json!({ "ok": true, "rules_count": meta.rules.len() }),
        Err(e) => json!({ "ok": false, "error": e.to_string() }),
    }
}

fn exec_clear_pending(store: &ProjectStore, ids: &[String]) -> (Value, usize) {
    let Ok(mut pending) = store.load_pending() else {
        return (json!({ "ok": false, "error": "读取 pending 失败" }), 0);
    };
    let before = pending.len();
    pending.retain(|p| !ids.contains(&p.id));
    let cleared = before - pending.len();
    match store.save_pending(&mut pending) {
        Ok(()) => (
            json!({ "ok": true, "cleared": cleared, "remaining": pending.len() }),
            cleared,
        ),
        Err(e) => (json!({ "ok": false, "error": e.to_string() }), 0),
    }
}

fn exec_suggest_hardening(store: &ProjectStore, args: &Value) -> Value {
    let rule_id = args.get("rule_id").and_then(|v| v.as_str()).unwrap_or("").trim();
    let symptom = args.get("symptom").and_then(|v| v.as_str()).unwrap_or("").trim();
    let suggested_kind = args
        .get("suggested_kind")
        .and_then(|v| v.as_str())
        .unwrap_or("check")
        .trim();
    let suggested_snippet = args
        .get("suggested_snippet")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim();
    if rule_id.is_empty() || symptom.is_empty() {
        return json!({ "ok": false, "error": "缺少 rule_id 或 symptom" });
    }
    let mut items = load_hardening_suggestions(store);
    items.retain(|i| i.rule_id != rule_id);
    items.insert(
        0,
        HardeningSuggestion {
            id: format!("hdn_{}", &uuid::Uuid::new_v4().simple().to_string()[..6]),
            rule_id: rule_id.to_string(),
            symptom: symptom.to_string(),
            suggested_kind: suggested_kind.to_string(),
            suggested_snippet: suggested_snippet.to_string(),
            created_at: Utc::now().to_rfc3339(),
        },
    );
    match save_hardening_suggestions(store, &items) {
        Ok(()) => json!({ "ok": true, "total": items.len() }),
        Err(e) => json!({ "ok": false, "error": e.to_string() }),
    }
}

fn build_tiny_agent_tools() -> Value {
    json!([
        {
            "type": "function",
            "function": {
                "name": "read_session",
                "description": "读取指定会话的原话块列表（含块号 U#/A#、变更区、受保护块列表）",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "session_id": { "type": "string" }
                    },
                    "required": ["session_id"]
                }
            }
        },
        {
            "type": "function",
            "function": {
                "name": "apply_prune",
                "description": "提交只删不改的剪辑区间，由确定性脚本生成精简阅读版并插入接续标记。严禁包含受保护块。",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "session_id": { "type": "string" },
                        "deletes": {
                            "type": "array",
                            "items": {
                                "type": "object",
                                "properties": {
                                    "start_block": { "type": "string" },
                                    "end_block": { "type": "string" },
                                    "continue_from": { "type": "string" },
                                    "reason": { "type": "string" }
                                },
                                "required": ["start_block", "end_block"]
                            }
                        }
                    },
                    "required": ["session_id", "deletes"]
                }
            }
        },
        {
            "type": "function",
            "function": {
                "name": "update_rules_and_index",
                "description": "更新总目录置顶的《长期规则》列表（仅保留当前生效规则，每条须带原文档出处 source_ref）以及会话简短标题",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "rules": {
                            "type": "array",
                            "items": {
                                "type": "object",
                                "properties": {
                                    "id": { "type": "string" },
                                    "text": { "type": "string" },
                                    "source_ref": { "type": "string" }
                                },
                                "required": ["id", "text", "source_ref"]
                            }
                        },
                        "session_titles": {
                            "type": "array",
                            "items": {
                                "type": "object",
                                "properties": {
                                    "session_id": { "type": "string" },
                                    "title": { "type": "string" }
                                },
                                "required": ["session_id", "title"]
                            }
                        }
                    }
                }
            }
        },
        {
            "type": "function",
            "function": {
                "name": "clear_pending",
                "description": "清空已经合并进长期规则的 pending 变更 ID",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "ids": {
                            "type": "array",
                            "items": { "type": "string" }
                        }
                    },
                    "required": ["ids"]
                }
            }
        },
        {
            "type": "function",
            "function": {
                "name": "suggest_hardening",
                "description": "仅在本机记录一条“文字规则升级为硬门禁”的建议（绝不改 Git 工作区），供白天开发时写入 .tbrain/contract.toml",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "rule_id": { "type": "string" },
                        "symptom": { "type": "string" },
                        "suggested_kind": { "type": "string", "enum": ["check", "fitness"] },
                        "suggested_snippet": { "type": "string" }
                    },
                    "required": ["rule_id", "symptom", "suggested_kind"]
                }
            }
        }
    ])
}
