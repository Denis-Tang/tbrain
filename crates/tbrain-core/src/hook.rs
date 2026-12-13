use crate::config::{ProjectConfig, TbrainConfig};
use crate::flag::{pending_quote, pending_statuses, FlagStatus};
use crate::role::{detect_role, role_and_caller, AgentRole};
use crate::search::build_push_recall;
use crate::storage::{collapse_whitespace, parse_flexible_timestamp, ProjectStore};
use crate::usage::Usage;
use anyhow::Result;
use chrono::{DateTime, Local, Utc};
use serde_json::{json, Value};
use std::fs;
use std::path::Path;

pub(crate) const POWERSHELL_COMMAND_HINT: &str = "在 PowerShell 中执行带引号的路径时，请在命令前加 `& `。";

pub(crate) fn injected_command(exe: &Path) -> String {
    if !exe.is_absolute() || !exe.file_stem().and_then(|stem| stem.to_str())
        .is_some_and(|stem| stem.eq_ignore_ascii_case("tbrain"))
    {
        return "tbrain".into();
    }
    let path = exe.to_string_lossy().replace('\\', "/");
    let path = if let Some(path) = path.strip_prefix("//?/UNC/") {
        format!("//{path}")
    } else {
        path.strip_prefix("//?/").unwrap_or(&path).to_string()
    };
    if path.contains(char::is_whitespace) {
        format!("\"{path}\"")
    } else {
        path
    }
}

pub(crate) fn current_injected_command() -> String {
    std::env::current_exe().map_or_else(|_| "tbrain".into(), |exe| injected_command(&exe))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn injection_formats_absolute_tbrain_and_falls_back_for_test_executables() {
        #[cfg(windows)]
        let (plain, spaced) = (r"C:\Tools\TBRAIN.exe", r"C:\My Tools\tbrain.exe");
        #[cfg(not(windows))]
        let (plain, spaced) = ("/Tools/TBRAIN.exe", "/My Tools/tbrain.exe");
        assert_eq!(injected_command(Path::new(plain)), plain.replace('\\', "/"));
        assert_eq!(injected_command(Path::new(spaced)), format!("\"{}\"", spaced.replace('\\', "/")));
        assert_eq!(injected_command(&std::env::current_exe().unwrap()), "tbrain");
    }

    #[test]
    fn only_first_pre_invocation_of_a_turn_is_handled() {
        assert!(!is_follow_up_invocation("pre_invocation", &json!({ "invocationNum": 0 })));
        assert!(!is_follow_up_invocation("pre_invocation", &json!({})));
        assert!(is_follow_up_invocation("pre_invocation", &json!({ "invocationNum": 3 })));
        assert!(!is_follow_up_invocation("user_prompt", &json!({ "invocationNum": 3 })));
    }

    #[test]
    fn reads_last_antigravity_planner_reply_from_transcript() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("transcript.jsonl");
        let rows = [
            json!({ "step_index": 0, "source": "USER_EXPLICIT", "type": "USER_INPUT", "content": "<USER_REQUEST>hi</USER_REQUEST>" }),
            json!({ "step_index": 1, "source": "MODEL", "type": "PLANNER_RESPONSE", "content": "第一段回答" }),
            json!({ "step_index": 2, "source": "MODEL", "type": "PLANNER_RESPONSE", "tool_calls": [{ "name": "read_file" }] }),
            json!({ "step_index": 3, "source": "MODEL", "type": "GENERIC", "content": "tool output" }),
            json!({ "step_index": 4, "source": "MODEL", "type": "PLANNER_RESPONSE", "content": "最终回答" }),
            json!({ "step_index": 5, "source": "MODEL", "type": "PLANNER_RESPONSE", "tool_calls": [] }),
        ];
        let text: Vec<String> = rows.iter().map(Value::to_string).collect();
        fs::write(&path, text.join("\n")).unwrap();
        assert_eq!(read_latest_assistant_from_transcript(&path).as_deref(), Some("最终回答"));
    }
}

/// Unified fast hook handler for all 5 hosts:
/// antigravity, codex, claude, pi, dsh.
pub fn handle_hook(cfg: &TbrainConfig, host: &str, event: &str, payload: &Value) -> Result<Value> {
    if is_follow_up_invocation(event, payload) {
        // Antigravity fires PreInvocation before EVERY model call in a turn
        // (invocationNum 0, 1, 2, ... after each tool round). Only the first one
        // carries a new user message; later ones would just repeat work on the
        // critical path, so answer them instantly and keep them out of usage stats.
        return Ok(json!({}));
    }
    let mut usage = Usage::start("hook");
    let (role, caller) = if usage.enabled() {
        role_and_caller(Some(host), payload, &cfg.role_policy)
    } else {
        (detect_role(host, payload, &cfg.role_policy), None)
    };
    let cwd = extract_cwd(payload);
    let project = cfg.resolve_project_for_cwd(&cwd);
    let result = match project {
        Some(project) => handle_project_hook(cfg, host, event, payload, project, &cwd, &role),
        None => Ok((String::new(), 0)),
    };
    let result = result.map(|(context, pushed)| {
        usage.injected_chars = Some(context.chars().count());
        usage.push_recall = Some(pushed > 0);
        usage.n_hits = Some(pushed);
        wrap_host_output(host, event, &context)
    });
    if usage.enabled() {
        usage.project = project.map(|project| project.id.clone());
        usage.event = Some(match event {
            "session_start" | "post_compact" | "user_prompt" | "pre_invocation" | "stop"
            | "session_end" => event.into(),
            _ => "other".into(),
        });
        usage.out_chars = result.as_ref().map_or(3, |out| out.to_string().chars().count() + 1);
        usage.injected_chars.get_or_insert(0);
        usage.push_recall.get_or_insert(false);
        usage.finish(&role, caller, result.as_ref().err());
    }
    result
}

fn handle_project_hook(
    cfg: &TbrainConfig,
    host: &str,
    event: &str,
    payload: &Value,
    project: &ProjectConfig,
    cwd: &str,
    role: &AgentRole,
) -> Result<(String, usize)> {
    if let AgentRole::Worker { .. } = role {
        // Worker NEVER creates sessions or writes memory.
        if cfg.role_policy.worker_read_rules && event == "session_start" {
            let store = ProjectStore::new(&cfg.memory_root, &project.id, &project.name);
            if store.index_path().exists() {
                let text = format!(
                    "[Tbrain 只读规则提示] 当前为 Worker 子任务，不记录会话记忆。如需参考项目长期规则请查阅：{}",
                    store.index_path().display()
                );
                return Ok((text, 0));
            }
        }
        return Ok((String::new(), 0));
    }

    let host_session_id = extract_session_id(payload, cwd);
    let store = ProjectStore::new(&cfg.memory_root, &project.id, &project.name);
    let _guard = store.lock()?;
    store.ensure_initialized()?;
    let now = extract_event_timestamp(payload).unwrap_or_else(Utc::now);
    let origin = crate::gitinfo::worktree_of(Path::new(cwd));
    if matches!(event, "user_prompt" | "pre_invocation" | "stop" | "session_end") {
        // Whichever event first sees the session records the worktree it runs in.
        let host_key = format!("{}:{}", host.to_ascii_lowercase(), host_session_id);
        if !store.load_active_state()?.by_host_key.contains_key(&host_key) {
            store.open_session(host, &host_session_id, now, origin.as_ref())?;
        }
    }

    match event {
        "session_start" | "post_compact" => {
            let rec = store.open_session(host, &host_session_id, now, origin.as_ref())?;
            let context =
                build_startup_context(&store, project, &rec.session_id, host, &host_session_id)?;
            if !context.trim().is_empty() {
                let host_key = format!("{}:{}", host.to_ascii_lowercase(), host_session_id);
                store.mark_startup_delivered(&host_key)?;
            }
            Ok((context, 0))
        }
        "user_prompt" | "pre_invocation" => {
            let prompt = extract_prompt(payload);
            if !prompt.is_empty() {
                let _ = store.append_message(host, &host_session_id, "user", &prompt, now)?;
            }
            let state = store.load_active_state()?;
            let host_key = format!("{}:{}", host.to_ascii_lowercase(), host_session_id);
            let Some(rec) = state.by_host_key.get(&host_key) else {
                return Ok((String::new(), 0));
            };
            // Fallback for hosts whose SessionStart output never reached the model.
            let mut context = if rec.last_round == 1
                && event == "pre_invocation"
                && !rec.startup_delivered
            {
                build_startup_context(&store, project, &rec.session_id, host, &host_session_id)?
            } else {
                String::new()
            };
            let already_pushed = rec.pushed_blocks.iter().cloned().collect();
            let mut pushed = 0;
            if let Some((push_context, keys)) =
                build_push_recall(&store, project, &rec.session_id, &prompt, &already_pushed)?
            {
                store.record_pushed_blocks(&host_key, &keys)?;
                if !context.is_empty() {
                    context.push_str("\n\n");
                }
                context.push_str(&push_context);
                pushed = keys.len();
            }
            Ok((context, pushed))
        }
        "stop" | "session_end" => {
            // 1. Direct assistant reply from payload if provided
            let reply = extract_assistant_reply(payload);
            if !reply.is_empty() {
                let _ = store.append_message(host, &host_session_id, "assistant", &reply, now)?;
            } else if let Some(tp) = extract_transcript_path(payload) {
                // 2. Fallback: tail host transcript jsonl for final visible assistant message
                if let Some(last_reply) = read_latest_assistant_from_transcript(Path::new(&tp)) {
                    let _ = store.append_message(
                        host,
                        &host_session_id,
                        "assistant",
                        &last_reply,
                        now,
                    )?;
                }
            }
            Ok((String::new(), 0))
        }
        _ => Ok((String::new(), 0)),
    }
}

pub fn extract_event_timestamp(payload: &Value) -> Option<DateTime<Utc>> {
    [
        "timestamp",
        "session_date",
        "sessionDate",
        "event_at",
        "eventAt",
        "created_at",
        "createdAt",
    ]
    .iter()
    .filter_map(|key| payload.get(key).and_then(Value::as_str))
    .find_map(parse_flexible_timestamp)
}

pub fn build_startup_context(
    store: &ProjectStore,
    project: &ProjectConfig,
    session_id: &str,
    host: &str,
    host_session_id: &str,
) -> Result<String> {
    let meta = store.load_index_meta()?;
    let pending = store.load_pending()?;
    let statuses = pending_statuses(&pending);
    let host_key = format!("{}:{}", host.to_ascii_lowercase(), host_session_id);
    let command = current_injected_command();
    let id = &project.id;

    let mut lines = Vec::new();
    lines.push(format!(
        "[Tbrain 项目记忆 · {}] {}",
        project.name,
        store.index_path().display()
    ));
    lines.push(format!("当前会话 `{session_id}`，先看长期规则与未合并变更。"));

    if !meta.rules.is_empty() {
        lines.push("【已沉淀长期规则】".to_string());
        for r in meta.rules.iter().take(20) {
            lines.push(format!("- {} {} (出处: {})", r.id, r.text, r.source_ref));
        }
    } else {
        lines.push("【已沉淀长期规则】暂无。".to_string());
    }

    let today = Local::now().date_naive().to_string();
    let recent: Vec<_> = meta.rules.iter().filter(|rule| rule.updated_at == today).collect();
    if !recent.is_empty() {
        let ids = recent.iter().take(5).map(|r| r.id.as_str()).collect::<Vec<_>>().join(", ");
        lines.push(format!("【今日生效规则（{} 条）】{ids}", recent.len()));
        lines.push(format!(
            "撤销前先在会话说明，再执行 `{command} flag --project \"{id}\" --host-key \"{host_key}\" --kind revoke --target-rule <ID>`。"
        ));
    }

    if !meta.candidate_rules.is_empty() {
        lines.push(format!(
            "【待审批规则（{} 条）】`{command} rules --project \"{id}\"` 加以下选项",
            meta.candidate_rules.len()
        ));
        for rule in meta.candidate_rules.iter().take(5) {
            let text: String = collapse_whitespace(&rule.text).chars().take(100).collect();
            lines.push(format!(
                "- {text} ({}) `--approve {}` / `--reject {}`",
                rule.reason, rule.id, rule.id
            ));
        }
    }

    let mut read_example = None;
    if !pending.is_empty() {
        lines.push(format!(
            "【未合并变更（{} 条）】优先于旧规则，同一事项以“现行”为准，按出处核对原话。",
            pending.len()
        ));
        let items = pending.iter().zip(&statuses);
        for (p, status) in items.clone().filter(|(_, s)| s.status == FlagStatus::Current)
            .chain(items.filter(|(_, s)| s.status == FlagStatus::Superseded)).take(10)
        {
            let state = match status.superseded_by {
                Some(id) => format!("（已被 {id} 取代，勿用）"),
                None if status.in_chain => "（现行）".into(),
                None => "（待合并）".into(),
            };
            let mut item = format!(
                "- {}{state} [{} | {}] {} 第 {} 轮 ({})",
                p.id,
                p.kind.label(),
                p.user_timestamp,
                p.session_id,
                p.round,
                p.block_id
            );
            if let Some(t) = &p.target_rule {
                item.push_str(&format!(" | 涉及规则: {}", t));
            }
            if let Some(n) = &p.note {
                item.push_str(&format!(" | 摘要: {}", n));
            }
            let quote = if let Some(text) = p.user_text(store) {
                if status.status == FlagStatus::Current && read_example.is_none() {
                    read_example = Some(format!("\"{}\" --around-block {}", p.session_id, p.block_id));
                }
                pending_quote(&text, 120)
            } else {
                "（无法读取）".into()
            };
            item.push_str(&format!(" | 原话: {quote}"));
            lines.push(item);
        }
    }

    lines.push(format!(
        "规则冲突/新增/撤销时打标，改判时指明旧 ID：`{command} flag --project \"{id}\" --host-key \"{host_key}\" --kind conflict|new|revoke [--supersedes <chg_id>]`"
    ));
    let total_facts: usize = meta.sessions.iter().map(|s| s.key_facts.len()).sum();
    if total_facts > 0 {
        lines.push(format!("可搜 {total_facts} 条历史事实摘要，细节以原话为准。"));
    }
    // A new session may not have a U1 block yet.
    let target = read_example.unwrap_or_else(|| format!("\"{session_id}\""));
    lines.push(format!(
        "搜索示例：`{command} search --project \"{id}\" --query \"部署\" --json`\n\
         多跳问题拆成多个关键词分别搜索。若 `unexpanded_sessions` 或 `coverage_summary` 显示还有未展开会话，加 `--page 2` 翻页，或对具体会话用 `read --around-block`。\n\
         原话示例：`{command} read --project \"{id}\" --target {target} --view raw --json`\n\
         区分 [USER] 原话与 [ASSISTANT] 回复，助手估算不能作为用户事实。"
    ));
    if command.starts_with('"') {
        lines.push(POWERSHELL_COMMAND_HINT.into());
    }

    Ok(lines.join("\n"))
}

fn wrap_host_output(host: &str, event: &str, text: &str) -> Value {
    if text.trim().is_empty() {
        return json!({});
    }
    match host.to_ascii_lowercase().as_str() {
        "antigravity" | "agy" => json!({
            "injectSteps": [{ "systemMessage": { "systemMessage": text } }]
        }),
        "pi" | "dsh" => json!({
            "additionalContext": text
        }),
        _ => {
            let hook_event_name = match event {
                "session_start" => "SessionStart",
                "post_compact" => "PostCompact",
                "user_prompt" | "pre_invocation" => "UserPromptSubmit",
                _ => "SessionStart",
            };
            json!({
                "hookSpecificOutput": {
                    "hookEventName": hook_event_name,
                    "additionalContext": text
                }
            })
        }
    }
}

fn extract_cwd(payload: &Value) -> String {
    if let Some(s) = payload.get("cwd").and_then(|v| v.as_str()) {
        if !s.trim().is_empty() {
            return s.trim().to_string();
        }
    }
    if let Some(arr) = payload.get("workspacePaths").and_then(|v| v.as_array()) {
        if let Some(first) = arr.first().and_then(|v| v.as_str()) {
            if !first.trim().is_empty() {
                return first.trim().to_string();
            }
        }
    }
    std::env::current_dir()
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_default()
}

fn extract_session_id(payload: &Value, cwd: &str) -> String {
    for key in [
        "session_id",
        "sessionId",
        "conversationId",
        "thread_id",
        "threadId",
    ] {
        if let Some(s) = payload.get(key).and_then(|v| v.as_str()) {
            if !s.trim().is_empty() {
                return s.trim().to_string();
            }
        }
    }
    format!("cwd-{}", crate::config::slugify_project_id(cwd))
}

fn is_follow_up_invocation(event: &str, payload: &Value) -> bool {
    event == "pre_invocation"
        && payload
            .get("invocationNum")
            .and_then(Value::as_i64)
            .is_some_and(|n| n > 0)
}

fn extract_prompt(payload: &Value) -> String {
    for key in ["prompt", "lastUserInput", "user_prompt", "message"] {
        if let Some(s) = payload.get(key).and_then(|v| v.as_str()) {
            if !s.trim().is_empty() {
                return s.to_string();
            }
        }
    }
    String::new()
}

fn extract_assistant_reply(payload: &Value) -> String {
    for key in [
        "assistant_reply",
        "assistantReply",
        "last_assistant_message",
        "lastAssistantMessage",
        "response",
    ] {
        if let Some(s) = payload.get(key).and_then(|v| v.as_str()) {
            if !s.trim().is_empty() {
                return s.to_string();
            }
        }
    }
    String::new()
}

fn extract_transcript_path(payload: &Value) -> Option<String> {
    for key in ["transcript_path", "transcriptPath"] {
        if let Some(s) = payload.get(key).and_then(|v| v.as_str()) {
            if !s.trim().is_empty() {
                return Some(s.trim().to_string());
            }
        }
    }
    None
}

fn read_latest_assistant_from_transcript(path: &Path) -> Option<String> {
    if !path.exists() {
        return None;
    }
    let raw = fs::read_to_string(path).ok()?;
    for line in raw.lines().rev() {
        let Ok(row) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        // Antigravity: {"source":"MODEL","type":"PLANNER_RESPONSE","content":"..."};
        // tool-call-only planner steps carry no content and are skipped.
        if row.get("type").and_then(Value::as_str) == Some("PLANNER_RESPONSE") {
            if let Some(text) = row.get("content").and_then(Value::as_str) {
                if !text.trim().is_empty() {
                    return Some(text.to_string());
                }
            }
            continue;
        }
        // Claude / Pi / Codex common transcript shapes
        let role = row
            .get("role")
            .or_else(|| row.pointer("/message/role"))
            .or_else(|| row.pointer("/payload/role"))
            .and_then(|v| v.as_str())
            .unwrap_or("");
        if role != "assistant" {
            continue;
        }
        let content = row
            .get("content")
            .or_else(|| row.pointer("/message/content"))
            .or_else(|| row.pointer("/payload/content"));
        if let Some(text) = extract_text_from_content(content) {
            if !text.trim().is_empty() {
                return Some(text);
            }
        }
    }
    None
}

fn extract_text_from_content(val: Option<&Value>) -> Option<String> {
    let v = val?;
    if let Some(s) = v.as_str() {
        return Some(s.to_string());
    }
    if let Some(arr) = v.as_array() {
        let parts: Vec<&str> = arr
            .iter()
            .filter_map(|item| {
                let kind = item.get("type").and_then(|t| t.as_str()).unwrap_or("");
                if matches!(kind, "text" | "output_text") {
                    item.get("text").and_then(|t| t.as_str())
                } else {
                    None
                }
            })
            .collect();
        if !parts.is_empty() {
            return Some(parts.join("\n"));
        }
    }
    None
}
