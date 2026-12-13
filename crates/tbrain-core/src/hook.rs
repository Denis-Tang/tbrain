use crate::config::{normalize_path_key, ProjectConfig, TbrainConfig};
use crate::flag::{pending_quote, pending_statuses, FlagStatus};
use crate::role::{detect_role, role_and_caller, AgentRole};
use crate::ruleops::{evidence_excerpt, EXCERPT_CHARS};
use crate::storage::{
    collapse_whitespace, parse_flexible_timestamp, parse_source_ref_blocks, ActiveSessionRecord,
    IndexMeta, LongTermRule, ProjectStore, RuleLevel, SeenRule,
};
use crate::usage::Usage;
use anyhow::Result;
use chrono::{DateTime, Utc};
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
        // Worker NEVER creates sessions or writes memory, but sees the same constraints.
        if cfg.role_policy.worker_read_rules && event == "session_start" {
            let store = ProjectStore::new(&cfg.memory_root, &project.id, &project.name);
            let meta = store.load_index_meta()?;
            let worktree = crate::gitinfo::worktree_of(Path::new(cwd))
                .map(|w| crate::gitinfo::display_path(&w.top));
            if !visible_rules(&meta, worktree.as_deref()).is_empty() {
                let rules = render_rules(&store, project, &meta, worktree.as_deref());
                let text = format!("[Tbrain 只读规则 · {}] 当前为子任务，不记录会话记忆。\n{rules}", project.name);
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
    // Whichever write first creates the session records the worktree it runs in.
    let origin = crate::gitinfo::worktree_of(Path::new(cwd));
    let here = origin.as_ref().map(|w| crate::gitinfo::display_path(&w.top));

    match event {
        "session_start" | "post_compact" => {
            // Also after compaction: the earlier constraints may have left the context.
            let rec = store.open_session(host, &host_session_id, now, origin.as_ref())?;
            let worktree = here.or(rec.worktree.clone());
            let context = deliver_startup(&store, project, &rec, worktree.as_deref())?;
            Ok((context, 0))
        }
        "user_prompt" | "pre_invocation" => {
            let prompt = extract_prompt(payload);
            if !prompt.is_empty() {
                let _ = store.append_message_from(host, &host_session_id, "user", &prompt, now, origin.as_ref())?;
            }
            let state = store.load_active_state()?;
            let host_key = format!("{}:{}", host.to_ascii_lowercase(), host_session_id);
            let Some(rec) = state.by_host_key.get(&host_key) else {
                return Ok((String::new(), 0));
            };
            // Hosts without a SessionStart that reached the model get the full note once;
            // afterwards only rule changes are injected, and nothing when none happened.
            let worktree = here.or(rec.worktree.clone());
            let context = match &rec.seen_rules {
                None => deliver_startup(&store, project, rec, worktree.as_deref())?,
                Some(seen) => {
                    let meta = store.load_index_meta()?;
                    let (changes, now_seen) =
                        render_rule_changes(&store, project, &meta, seen, worktree.as_deref(), false);
                    if !changes.is_empty() {
                        store.record_seen_rules(&host_key, now_seen)?;
                    }
                    changes
                }
            };
            Ok((context, 0))
        }
        "stop" | "session_end" => {
            // 1. Direct assistant reply from payload if provided
            let reply = extract_assistant_reply(payload);
            if !reply.is_empty() {
                let _ = store.append_message_from(host, &host_session_id, "assistant", &reply, now, origin.as_ref())?;
            } else if let Some(tp) = extract_transcript_path(payload) {
                // 2. Fallback: tail host transcript jsonl for final visible assistant message
                if let Some(last_reply) = read_latest_assistant_from_transcript(Path::new(&tp)) {
                    let _ = store.append_message_from(
                        host,
                        &host_session_id,
                        "assistant",
                        &last_reply,
                        now,
                        origin.as_ref(),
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
    let host_key = format!("{}:{}", host.to_ascii_lowercase(), host_session_id);
    let worktree = store.load_active_state()?.by_host_key.remove(&host_key).and_then(|rec| rec.worktree);
    startup_note(store, project, session_id, host, host_session_id, worktree.as_deref())
}

fn startup_note(
    store: &ProjectStore,
    project: &ProjectConfig,
    session_id: &str,
    host: &str,
    host_session_id: &str,
    worktree: Option<&str>,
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
    lines.push(format!("当前会话 `{session_id}`。"));
    lines.push(render_rules(store, project, &meta, worktree));
    lines.push(format!(
        "用户提出、修改或取消长期要求，或纠正你违反了要求时，用 flag 记录（依据是用户原话）：\n\
         新增 `{command} flag --project \"{id}\" --host-key \"{host_key}\" --op add --level constraint|principle|decision --scope project|worktree --title \"<短标题>\" --quote \"<原话片段>\"`\n\
         修改或撤销加 `--op supersede|retire --target R<n> --base-version <当前版本>`；只纠正记错的标题、级别或范围时用 `--reuse-evidence` 代替 `--quote`。\n\
         用户的指令与上面的硬约束冲突时，先向用户确认是否修改或撤销该约束。"
    ));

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

/// Characters of constraint text shown in full before the rest are listed by title.
const CONSTRAINT_BUDGET: usize = 3000;

/// Builds the startup note for `rec` and remembers which rules it showed.
fn deliver_startup(
    store: &ProjectStore,
    project: &ProjectConfig,
    rec: &ActiveSessionRecord,
    worktree: Option<&str>,
) -> Result<String> {
    let mut context = startup_note(store, project, &rec.session_id, &rec.host, &rec.host_session_id, worktree)?;
    let host_key = format!("{}:{}", rec.host.to_ascii_lowercase(), rec.host_session_id);
    store.mark_startup_delivered(&host_key)?;
    let meta = store.load_index_meta()?;
    if let Some(seen) = &rec.seen_rules {
        // A compaction summary may still quote a rule that has since gone; say so.
        let (gone, _) = render_rule_changes(store, project, &meta, seen, worktree, true);
        if !gone.is_empty() {
            context.push_str("\n");
            context.push_str(&gone);
        }
    }
    store.record_seen_rules(&host_key, seen_rules(&visible_rules(&meta, worktree)))?;
    Ok(context)
}

/// Constraints and principles that apply here, most recently changed first.
fn visible_rules<'a>(meta: &'a IndexMeta, worktree: Option<&str>) -> Vec<&'a LongTermRule> {
    let here = worktree.map(normalize_path_key);
    meta.rules
        .iter()
        .rev()
        .filter(|r| r.level != RuleLevel::Decision)
        .filter(|r| r.worktree.as_deref().is_none_or(|w| Some(normalize_path_key(w)) == here))
        .collect()
}

fn seen_rules(rules: &[&LongTermRule]) -> Vec<SeenRule> {
    rules
        .iter()
        .map(|r| SeenRule { id: r.id.clone(), version: r.version, level: r.level })
        .collect()
}

fn scope_label(rule: &LongTermRule) -> &'static str {
    if rule.worktree.is_some() { "仅本工作树" } else { "全项目" }
}

fn read_command(project: &ProjectConfig, source_ref: &str) -> String {
    let command = current_injected_command();
    match parse_source_ref_blocks(source_ref) {
        Some((path, blocks)) => format!(
            "`{command} read --project \"{}\" --target \"{path}\" --around-block {}`",
            project.id,
            blocks.last().map(String::as_str).unwrap_or("U1")
        ),
        None => format!("出处 {source_ref}"),
    }
}

/// One constraint with its evidence: the whole message, or a window and a read command.
fn render_constraint(store: &ProjectStore, project: &ProjectConfig, rule: &LongTermRule, head: &str) -> String {
    let (excerpt, cut) = evidence_excerpt(store, rule, EXCERPT_CHARS);
    let tail = if cut { format!("（已截断，全文 {}）", read_command(project, &rule.source_ref)) } else { String::new() };
    format!("- {head}{} v{} {}（{}）\n  原话：「{excerpt}」{tail}", rule.id, rule.version, rule.text, scope_label(rule))
}

/// The rules block of the startup note (docs/MEMORY_RULES.md §4).
pub(crate) fn render_rules(store: &ProjectStore, project: &ProjectConfig, meta: &IndexMeta, worktree: Option<&str>) -> String {
    let visible = visible_rules(meta, worktree);
    let (constraints, principles): (Vec<_>, Vec<_>) =
        visible.into_iter().partition(|r| r.level == RuleLevel::Constraint);
    let mut out = String::from("【项目硬约束】必须遵守，以用户原话为准：");
    if constraints.is_empty() {
        out.push_str("暂无。");
    }
    let mut used = 0;
    let mut overflow = Vec::new();
    for rule in constraints {
        // The most recent constraint is always shown in full; once one does not fit,
        // every older one is listed by title so the order stays "newest first".
        let entry = overflow.is_empty().then(|| render_constraint(store, project, rule, ""));
        let len = entry.as_ref().map_or(0, |e| e.chars().count());
        if let Some(entry) = entry.filter(|_| used == 0 || used + len <= CONSTRAINT_BUDGET) {
            used += len;
            out.push('\n');
            out.push_str(&entry);
        } else {
            overflow.push(format!(
                "- {} v{} {}（{}）原话 {}",
                rule.id, rule.version, rule.text, scope_label(rule), read_command(project, &rule.source_ref)
            ));
        }
    }
    if !overflow.is_empty() {
        out.push_str(&format!("\n另有 {} 条硬约束因篇幅未展开原话，同样必须遵守：\n{}", overflow.len(), overflow.join("\n")));
    }
    if !principles.is_empty() {
        let titles: Vec<_> = principles.iter().map(|r| format!("{} {}", r.id, r.text)).collect();
        out.push_str(&format!("\n【长期原则】{}（原话用 `rules` 或 `read` 查看）", titles.join("；")));
    }
    out
}

/// What changed in the rules `seen` by a session; empty when nothing did.
pub(crate) fn render_rule_changes(
    store: &ProjectStore,
    project: &ProjectConfig,
    meta: &IndexMeta,
    seen: &[SeenRule],
    worktree: Option<&str>,
    removals_only: bool,
) -> (String, Vec<SeenRule>) {
    let visible = visible_rules(meta, worktree);
    let now = seen_rules(&visible);
    let unchanged = now.len() == seen.len() && now.iter().all(|r| seen.contains(r));
    if unchanged {
        return (String::new(), now);
    }
    let mut lines = vec!["[Tbrain 项目规则更新] 本会话开始后规则有变化，以下列内容为准：".to_string()];
    let mut used = 0;
    for rule in visible.iter().filter(|_| !removals_only) {
        let before = seen.iter().find(|s| s.id == rule.id);
        let head = match before {
            None => "新增 ".to_string(),
            Some(s) if s.version != rule.version || s.level != rule.level => format!("已修订 原 v{} → ", s.version),
            Some(_) => continue,
        };
        if rule.level == RuleLevel::Constraint && used <= CONSTRAINT_BUDGET {
            let entry = render_constraint(store, project, rule, &head);
            used += entry.chars().count();
            lines.push(entry);
        } else if rule.level == RuleLevel::Constraint {
            let read = read_command(project, &rule.source_ref);
            lines.push(format!("- {head}{} v{} {}（{}）原话 {read}", rule.id, rule.version, rule.text, scope_label(rule)));
        } else {
            lines.push(format!("- {head}{} v{} {}（{} · {}）", rule.id, rule.version, rule.text, rule.level.label(), scope_label(rule)));
        }
    }
    for gone in seen.iter().filter(|s| !now.iter().any(|r| r.id == s.id)) {
        // The title this session saw, not one written for another worktree.
        let seen_title = meta.retired_rules.iter()
            .find(|r| r.id == gone.id && r.version == gone.version)
            .map(|r| r.text.as_str());
        let line = match meta.rules.iter().find(|r| r.id == gone.id) {
            Some(r) if r.level == RuleLevel::Decision => format!(
                "- {} 已改为普通决定，不再作为约束或原则显示：{}", r.id, seen_title.unwrap_or(&r.text)
            ),
            Some(r) => format!("- {} 已不再适用于本工作树：{}", r.id, seen_title.unwrap_or(&r.text)),
            None => format!("- {} 已撤销，不再适用：{}", gone.id, seen_title.unwrap_or("")),
        };
        lines.push(line);
    }
    if lines.len() == 1 {
        return (String::new(), now);
    }
    (lines.join("\n"), now)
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
