use crate::config::{normalize_path_key, ProjectConfig, TbrainConfig};
use crate::origin::is_host_notice;
use crate::r1_hooks::R2Ablations;
use crate::r2_unified::{
    compact_revocation_tombstones, compact_startup_footer, MAX_REVOCATION_TOMBSTONES,
};
use crate::role::{detect_role, is_antigravity, role_and_caller, AgentRole};
use crate::ruleops::{evidence_excerpt, EXCERPT_CHARS};
use crate::storage::{
    collapse_whitespace, parse_flexible_timestamp, parse_source_ref, ActiveSessionRecord,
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

    // S36
    #[test]
    fn messages_added_while_antigravity_works_are_stored_at_the_end_of_the_turn() {
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = TbrainConfig::default();
        cfg.role_policy.ignore_subprocesses = false;
        cfg.memory_root = dir.path().join("memory");
        let repo = dir.path().join("repo").display().to_string();
        let project = cfg.upsert_project("Demo".into(), vec![repo.clone()]);
        let store = ProjectStore::new(&cfg.memory_root, &project.id, &project.name);
        let log = dir.path().join("transcript.jsonl");
        let mut rows = Vec::new();
        let mut say = |minute: u32, kind: &str, text: &str| {
            let user = kind == "USER_INPUT";
            let content = if user { format!("<USER_REQUEST>\n{text}\n</USER_REQUEST>\n<ADDITIONAL_METADATA>x</ADDITIONAL_METADATA>") } else { text.into() };
            rows.push(json!({ "type": kind, "source": if user { "USER_EXPLICIT" } else { "MODEL" }, "content": content,
                "created_at": format!("2026-12-01T08:{minute:02}:00Z") }).to_string());
            let cut: Vec<String> = rows.iter().map(|row| row.replace("结尾", "<truncated>")).collect();
            fs::write(&log, cut.join("\n")).unwrap();
            fs::write(dir.path().join("transcript_full.jsonl"), rows.join("\n")).unwrap();
        };
        let hook = |event: &str, minute: u32, extra: Value| {
            let mut payload = json!({ "cwd": repo, "session_id": "s", "timestamp": format!("2026-12-01T08:{minute:02}:01Z"),
                "transcriptPath": log.display().to_string() });
            payload.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
            handle_hook(&cfg, "antigravity", event, &payload).unwrap();
        };
        let long = format!("{}结尾", "长".repeat(250));
        say(0, "USER_INPUT", "登记之前说的");
        say(1, "USER_INPUT", "换个配色");
        hook("pre_invocation", 1, json!({ "invocationNum": 0, "lastUserInput": "换个配色" }));
        say(2, "USER_INPUT", "忘记说了，只换蓝色");
        say(3, "USER_INPUT", &long);
        hook("pre_invocation", 3, json!({ "invocationNum": 4 }));
        say(4, "PLANNER_RESPONSE", "好了");
        hook("stop", 4, json!({}));
        hook("stop", 5, json!({}));
        say(6, "USER_INPUT", "换个配色");
        hook("pre_invocation", 6, json!({ "invocationNum": 0, "lastUserInput": "换个配色" }));
        say(7, "PLANNER_RESPONSE", "又换了");
        hook("stop", 7, json!({}));
        say(8, "USER_INPUT", "继续");
        hook("pre_invocation", 8, json!({ "invocationNum": 0, "lastUserInput": "继续" }));
        say(9, "USER_INPUT", "继续");
        say(10, "PLANNER_RESPONSE", "完成");
        hook("stop", 10, json!({}));
        hook("stop", 11, json!({}));
        let path = store.root.join(&store.load_index_meta().unwrap().sessions[0].raw_rel_path);
        let blocks: Vec<_> = crate::storage::read_and_parse_session(&path).unwrap().blocks.into_iter().map(|b| (b.block_id, b.content)).collect();
        let expected = [("U1", "换个配色"), ("U2", "忘记说了，只换蓝色"), ("U3", &long), ("A3", "好了"),
            ("U4", "换个配色"), ("A4", "又换了"), ("U5", "继续"), ("U6", "继续"), ("A6", "完成")];
        assert_eq!(blocks, expected.map(|(id, text)| (id.to_string(), text.to_string())));
    }

    #[test]
    fn antigravity_wakeups_and_late_transcript_repeats() {
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = TbrainConfig::default();
        cfg.role_policy.ignore_subprocesses = false;
        cfg.memory_root = dir.path().join("memory");
        let repo = dir.path().join("repo").display().to_string();
        let project = cfg.upsert_project("Demo".into(), vec![repo.clone()]);
        let store = ProjectStore::new(&cfg.memory_root, &project.id, &project.name);
        let log = dir.path().join("transcript.jsonl");
        let mut rows = String::new();
        let mut say = |minute, text: &str| {
            rows.push_str(&json!({"type":"USER_INPUT", "source":"USER_EXPLICIT",
                "created_at":format!("2026-12-01T08:{minute:02}:00Z"),
                "content":format!("<USER_REQUEST>{text}</USER_REQUEST>")}).to_string());
            rows.push('\n');
            fs::write(&log, &rows).unwrap();
        };
        let hook = |minute, event, text: &str| {
            let payload = json!({"workspacePaths":[repo], "conversationId":"s", "invocationNum":0,
                "timestamp":format!("2026-12-01T08:{minute:02}:01Z"), "transcriptPath":log,
                "lastUserInput":text, "assistantReply":format!("回复{minute}")});
            handle_hook(&cfg, "antigravity", event, &payload).unwrap();
        };
        let pre = |minute, text| hook(minute, "pre_invocation", text);
        let stop = |minute| hook(minute, "stop", "");
        let users = || {
            let path = store.root.join(&store.load_index_meta().unwrap().sessions[0].raw_rel_path);
            crate::storage::read_and_parse_session(&path).unwrap().blocks.into_iter()
                .filter(|b| b.role == "user").map(|b| b.content).collect::<Vec<_>>()
        };
        say(1, "继续");
        pre(1, "继续");
        stop(2);
        for minute in [3, 5] {
            pre(minute, "继续");
            stop(minute + 1);
        }
        assert_eq!(users(), ["继续"]);
        pre(7, "继续");
        assert_eq!(users(), ["继续"]);
        say(7, "继续");
        stop(8);
        say(9, "继续");
        pre(9, "继续");
        assert_eq!(users(), ["继续", "继续", "继续"]);
        say(10, "先别改");
        stop(11);
        pre(12, "继续");
        stop(13);
        pre(14, "先别改");
        stop(15);
        assert_eq!(users(), ["继续", "继续", "继续", "先别改"]);
        // The log cuts long messages; what the hook was given is whole.
        let long = format!("{}最后一条要求", "很长的话".repeat(100));
        let cut = long.chars().take(300).collect::<String>();
        for minute in [30, 32] {
            say(minute, &cut);
            pre(minute, &long);
            stop(minute + 1);
        }
        assert_eq!(users()[4..], [long.clone(), long.clone()]);
        fs::remove_file(&log).unwrap();
        pre(36, "先别改");
        pre(37, "先别改");
        stop(38);
        assert_eq!(users()[6..], ["先别改", "先别改"]);
        fs::remove_file(store.root.join(&store.load_index_meta().unwrap().sessions[0].raw_rel_path)).unwrap();
        pre(39, "文件没了也要存");
        assert_eq!(users(), ["文件没了也要存"]);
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

    #[test]
    fn transcript_fallback_stays_in_the_current_turn() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("transcript.jsonl");
        let previous_reply = json!({"role": "assistant", "content": "上一轮的回答"});
        let tool_call = json!({"message": {"role": "assistant", "content": [{"type": "tool_use"}]}});
        let tool_result = json!({"message": {"role": "user", "content": [{"type": "tool_result"}]}});
        let current_reply = json!({"role": "assistant", "content": "这一轮的回答"});
        for prompt in [
            json!({"type": "USER_INPUT", "source": "USER_EXPLICIT", "content": "新问题"}),
            json!({"role": "user", "content": "新问题"}),
            json!({"message": {"role": "user", "content": "新问题"}}),
            json!({"payload": {"role": "user", "content": "新问题"}}),
            json!({"type": "event_msg", "payload": {"type": "user_message", "message": "新问题"}}),
        ] {
            let cancelled = format!("{previous_reply}\n{prompt}\n{tool_call}\n{tool_result}\n");
            fs::write(&path, cancelled).unwrap();
            assert_eq!(read_latest_assistant_from_transcript(&path), None, "{prompt}");

            let answered = format!("{previous_reply}\n{prompt}\n{current_reply}\n{tool_call}\n{tool_result}\n");
            fs::write(&path, answered).unwrap();
            assert_eq!(read_latest_assistant_from_transcript(&path).as_deref(), Some("这一轮的回答"));
        }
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
        None => Ok((String::new(), None)),
    };
    let result = result.map(|(context, startup_count)| {
        usage.injected_chars = Some(context.chars().count());
        usage.push_recall = Some(false);
        usage.n_hits = Some(0);
        let user_markdown = if is_antigravity(host) && !role.is_worker()
            && payload["workspacePaths"].as_array().is_some_and(|paths| !paths.is_empty())
        {
            match (event, project, startup_count) {
                ("session_start" | "pre_invocation", Some(p), Some(n)) =>
                    Some(format!("已载入 Tbrain 记忆：{} · {n} 条规则", p.name)),
                ("session_start", None, _) =>
                    Some("这个文件夹没有登记到 Tbrain，这次对话不会用到记忆，也不会保存。".into()),
                _ => None,
            }
        } else {
            None
        };
        wrap_host_output(host, event, &context, user_markdown)
    });
    if usage.enabled() {
        usage.project = project.map(|project| project.id.clone());
        usage.event = Some(match event {
            "session_start" | "post_compact" | "user_prompt" | "user_message" | "pre_invocation"
            | "stop" | "session_end" => event.into(),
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
) -> Result<(String, Option<usize>)> {
    if let AgentRole::Worker { .. } = role {
        // Worker NEVER creates sessions or writes memory, but sees the same constraints.
        if cfg.role_policy.worker_read_rules && matches!(event, "session_start" | "post_compact") {
            let store = ProjectStore::new(&cfg.memory_root, &project.id, &project.name);
            let meta = store.load_index_meta()?;
            let worktree = crate::gitinfo::worktree_of(Path::new(cwd))
                .map(|w| crate::gitinfo::display_path(&w.top));
            if !visible_rules(&meta, worktree.as_deref()).is_empty() {
                let rules = render_rules(&store, project, &meta, worktree.as_deref());
                let text = format!("[Tbrain 只读规则 · {}] 当前为子任务，不记录会话记忆。\n{rules}", project.name);
                return Ok((text, None));
            }
        }
        return Ok((String::new(), None));
    }

    let host_session_id = extract_session_id(payload, cwd);
    let host_key = format!("{}:{}", host.to_ascii_lowercase(), host_session_id);
    let store = ProjectStore::new(&cfg.memory_root, &project.id, &project.name);
    let _guard = store.lock()?;
    let now = extract_event_timestamp(payload).unwrap_or_else(Utc::now);
    // Whichever write first creates the session records the worktree it runs in.
    let origin = crate::gitinfo::worktree_of(Path::new(cwd));
    let here = origin.as_ref().map(|w| crate::gitinfo::display_path(&w.top));
    let record_user = |text: &str, at| -> Result<()> {
        if is_antigravity(host) {
            store.append_user_words(host, &host_session_id, text, at, origin.as_ref())?;
        } else {
            store.append_message_from(host, &host_session_id, "user", text, at, origin.as_ref())?;
        }
        Ok(())
    };

    // None when it cannot be read: storing the words comes before checking for replays.
    let read_open_session = || {
        let rec = store.open_session(host, &host_session_id, now, origin.as_ref()).ok()?;
        crate::storage::read_and_parse_session(&store.root.join(&rec.session_rel_path)).ok()
    };

    match event {
        "session_start" | "post_compact" => {
            // Also after compaction: the earlier constraints may have left the context.
            let rec = store.open_session(host, &host_session_id, now, origin.as_ref())?;
            let worktree = here.or(rec.worktree.clone());
            deliver_startup(&store, project, &rec, worktree.as_deref())
        }
        "user_prompt" | "pre_invocation" => {
            let prompt = extract_prompt(payload);
            if !prompt.is_empty() && !is_host_notice(host, &prompt) {
                let replay = event == "pre_invocation" && is_antigravity(host)
                    && read_open_session().is_some_and(|session| antigravity_replay(&session, payload, &prompt));
                if !replay {
                    record_user(&prompt, now)?;
                }
            }
            let state = store.load_active_state()?;
            let Some(rec) = state.by_host_key.get(&host_key) else {
                return Ok((String::new(), None));
            };
            // Hosts without a SessionStart that reached the model get the full note once;
            // afterwards only rule changes are injected, and nothing when none happened.
            let worktree = here.or(rec.worktree.clone());
            let context = match &rec.seen_rules {
                None => return deliver_startup(&store, project, rec, worktree.as_deref()),
                Some(seen) => {
                    // Rules kept only in the index would look withdrawn while it cannot be read.
                    let Ok(meta) = store.index_for_update() else { return Ok((String::new(), None)) };
                    let (changes, now_seen) =
                        render_rule_changes(&store, project, &meta, seen, worktree.as_deref(), false);
                    if !changes.is_empty() {
                        store.record_seen_rules(&host_key, now_seen)?;
                    }
                    changes
                }
            };
            Ok((context, None))
        }
        // Words the user sends while the agent is working. The host cannot take any context
        // back at this point, so nothing is injected and no rule is marked as seen.
        "user_message" => {
            let prompt = extract_prompt(payload);
            if !prompt.is_empty() && !is_host_notice(host, &prompt) {
                store.append_message_from(host, &host_session_id, "user", &prompt, now, origin.as_ref())?;
            }
            Ok((String::new(), None))
        }
        "stop" | "session_end" => {
            if is_antigravity(host) {
                if let Some(session) = read_open_session() {
                    for (text, at) in unrecorded_antigravity_messages(&session, payload).unwrap_or_default() {
                        record_user(&text, at)?;
                    }
                }
            }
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
            Ok((String::new(), None))
        }
        _ => Ok((String::new(), None)),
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

fn startup_note(
    store: &ProjectStore,
    project: &ProjectConfig,
    meta: &IndexMeta,
    session_id: &str,
    host_key: &str,
    worktree: Option<&str>,
) -> String {
    let command = current_injected_command();
    let id = &project.id;
    let compact = !R2Ablations::from_env().no_compact_startup;

    let mut lines = Vec::new();
    if compact {
        lines.push(format!("[Tbrain 项目记忆 · {}] 会话 `{session_id}`", project.name));
        lines.push(render_rules(store, project, meta, worktree));
        lines.push(compact_startup_footer(&command, id, host_key));
    } else {
        lines.push(format!(
            "[Tbrain 项目记忆 · {}] {}",
            project.name,
            store.index_path().display()
        ));
        lines.push(format!("当前会话 `{session_id}`。"));
        lines.push(render_rules(store, project, meta, worktree));
        lines.push(format!(
            "用户提出、修改或取消长期要求，或纠正你违反了要求时，用 flag 记录（依据是用户原话）：\n\
             新增 `{command} flag --project \"{id}\" --host-key \"{host_key}\" --op add --level constraint|principle|decision --scope project|worktree --title \"<短标题>\" --quote \"<原话片段>\"`\n\
             修改或撤销加 `--op supersede|retire --target R<n> --base-version <当前版本>`；只纠正记错的标题、级别或范围时用 `--reuse-evidence` 代替 `--quote`。\n\
             用户因为你没做到而再次强调或纠正一条已有规则时不要新增，用 `--op repeat --target R<n> --quote \"<原话片段>\"` 记一次；布置任务时顺带提到规则不用记。用户明说要改或取消某条约束时，直接记录，不用再确认；只是这次的要求和硬约束冲突、没说要改约束时，先问用户是否修改或撤销。"
        ));

        lines.push(format!(
            "查以前说过的话：`{command} search --project \"{id}\" --query \"<关键词>\"`。关键词用记忆原文的语言，几件事分开搜；问题带时间（“上周”“two weeks ago”）就原样写进查询。\n\
             结果先列用户原话 [USER]，再列助手回复 [ASSISTANT]；助手的估算不能当作用户事实。第一行写明还有多少没显示，需要就加 `--page 2`。算日子以结果给出的日期和天数为准。\n\
             要细看就先读整场，一次可读多场：`{command} read --project \"{id}\" --target \"<会话路径>\"`；会话很长时才加 `--around-block <消息编号>`。"
        ));
    }
    if command.starts_with('"') {
        lines.push(POWERSHELL_COMMAND_HINT.into());
    }

    lines.join("\n")
}

/// Characters of constraint text shown in full before the rest are listed by title.
const CONSTRAINT_BUDGET: usize = 3000;
const COMPACT_CONSTRAINT_BUDGET: usize = 1500;

/// Builds the startup note for `rec` and remembers which rules it showed.
fn deliver_startup(
    store: &ProjectStore,
    project: &ProjectConfig,
    rec: &ActiveSessionRecord,
    worktree: Option<&str>,
) -> Result<(String, Option<usize>)> {
    let meta = store.load_index_meta()?;
    let host_key = format!("{}:{}", rec.host.to_ascii_lowercase(), rec.host_session_id);
    let mut context = startup_note(store, project, &meta, &rec.session_id, &host_key, worktree);
    if let Some(seen) = &rec.seen_rules {
        // A compaction summary may still quote a rule that has since gone; say so.
        let (gone, _) = render_rule_changes(store, project, &meta, seen, worktree, true);
        if !gone.is_empty() {
            context.push('\n');
            context.push_str(&gone);
        }
    }
    let visible = visible_rules(&meta, worktree);
    store.record_seen_rules(&host_key, seen_rules(&visible))?;
    Ok((context, Some(visible.len())))
}

/// Rules that apply here: those the user had to repeat most, then the most
/// recently changed.
fn visible_rules<'a>(meta: &'a IndexMeta, worktree: Option<&str>) -> Vec<&'a LongTermRule> {
    let here = worktree.map(normalize_path_key);
    let mut rules: Vec<_> = meta.rules
        .iter()
        .rev()
        .filter(|r| r.worktree.as_deref().is_none_or(|w| Some(normalize_path_key(w)) == here))
        .collect();
    rules.sort_by_key(|r| std::cmp::Reverse(r.repeats.len()));
    rules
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
    match parse_source_ref(source_ref) {
        Some((path, block)) => {
            format!("`{command} read --project \"{}\" --target \"{path}\" --around-block {block}`", project.id)
        }
        None => format!("出处 {source_ref}"),
    }
}

/// One constraint with its evidence: the whole message, or a window and a read command.
fn render_constraint(store: &ProjectStore, project: &ProjectConfig, rule: &LongTermRule, head: &str) -> String {
    let (excerpt, cut) = evidence_excerpt(store, rule, EXCERPT_CHARS);
    let tail = if cut { format!("（已截断，全文 {}）", read_command(project, &rule.source_ref)) } else { String::new() };
    format!("- {head}{} v{} {}（{}{}）\n  原话：「{excerpt}」{tail}", rule.id, rule.version, rule.text, scope_label(rule), rule.repeat_note())
}

fn brief_rule(rule: &LongTermRule, head: &str) -> String {
    let title = collapse_whitespace(&rule.text);
    let scope = if rule.worktree.is_some() { "（仅本工作树）" } else { "" };
    let mut line = format!("- {head}{} v{} {title}{scope}{}", rule.id, rule.version, rule.repeat_note());
    let quote = collapse_whitespace(rule.quote.as_deref().unwrap_or_default());
    if !quote.is_empty() {
        let mut chars = quote.chars();
        line.push('「');
        line.extend(chars.by_ref().take(60));
        if chars.next().is_some() {
            line.push('…');
        }
        line.push('」');
    }
    line
}

fn render_briefs(project: &ProjectConfig, mut entries: Vec<(RuleLevel, String)>) -> String {
    let compact = !R2Ablations::from_env().no_compact_startup;
    let budget: usize = if compact { 1800 } else { 4000 };
    entries.sort_by_key(|(level, _)| *level == RuleLevel::Decision);
    let mut previous = None;
    let mut used = 0;
    for (level, line) in &mut entries {
        if previous != Some(*level) {
            let heading = if *level == RuleLevel::Decision {
                if compact {
                    "【决定与经验】已定背景，以用户现在说的为准。\n"
                } else {
                    "【决定与经验】已定背景，非硬约束。冲突时以用户现在说的为准。\n"
                }
            } else {
                "【长期原则】\n"
            };
            line.insert_str(0, heading);
            previous = Some(*level);
        }
        used += 1 + line.chars().count();
    }
    let mut more = String::new();
    if used > budget {
        let command = current_injected_command();
        let total = entries.len();
        while let Some((_, line)) = entries.pop() {
            used -= 1 + line.chars().count();
            let hidden = total - entries.len();
            more = format!("\n还有 {hidden} 条原则或决定，用 `{command} rules --project \"{}\"` 查看。", project.id);
            if used + more.chars().count() <= budget {
                break;
            }
        }
    }
    let mut out = String::new();
    for (_, line) in entries {
        out.push('\n');
        out.push_str(&line);
    }
    out + &more
}

/// The rules block of the startup note (docs/MEMORY_RULES.md §4).
pub(crate) fn render_rules(store: &ProjectStore, project: &ProjectConfig, meta: &IndexMeta, worktree: Option<&str>) -> String {
    let compact = !R2Ablations::from_env().no_compact_startup;
    let constraint_budget = if compact { COMPACT_CONSTRAINT_BUDGET } else { CONSTRAINT_BUDGET };
    let visible = visible_rules(meta, worktree);
    let often = visible.iter().any(|r| r.repeats.len() >= 2);
    let (constraints, briefs): (Vec<_>, Vec<_>) =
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
        if let Some(entry) = entry.filter(|_| used == 0 || used + len <= constraint_budget) {
            used += len;
            out.push('\n');
            out.push_str(&entry);
        } else {
            overflow.push(format!(
                "- {} v{} {}（{}{}）原话 {}",
                rule.id, rule.version, rule.text, scope_label(rule), rule.repeat_note(), read_command(project, &rule.source_ref)
            ));
        }
    }
    if !overflow.is_empty() {
        out.push_str(&format!("\n另有 {} 条硬约束因篇幅未展开原话，同样必须遵守：\n{}", overflow.len(), overflow.join("\n")));
    }
    out.push_str(&render_briefs(project, briefs.iter().map(|r| (r.level, brief_rule(r, ""))).collect()));
    if compact {
        let tombstones = compact_revocation_tombstones(
            &meta.rules,
            &meta.retired_rules,
            MAX_REVOCATION_TOMBSTONES,
        );
        if !tombstones.is_empty() {
            out.push_str("\n【已撤销墓碑】");
            for line in tombstones {
                out.push('\n');
                out.push_str(&line);
            }
        }
    }
    out.push_str(&crate::rules::damage_note(meta));
    if often {
        out.push_str("\n标明“重复纠正”的规则光靠提醒没有管住：动手前先逐条核对；能自动检查的，向用户提议在项目里加测试或检查脚本。");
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
    let mut briefs = Vec::new();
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
            briefs.push((rule.level, brief_rule(rule, &head)));
        }
    }
    for gone in seen.iter().filter(|s| !now.iter().any(|r| r.id == s.id)) {
        // The title this session saw, not one written for another worktree.
        let seen_title = meta.retired_rules.iter()
            .find(|r| r.id == gone.id && r.version == gone.version)
            .map(|r| r.text.as_str());
        let line = match meta.rules.iter().find(|r| r.id == gone.id) {
            Some(r) => format!("- {} 已不再适用于本工作树：{}", r.id, seen_title.unwrap_or(&r.text)),
            None => format!("- {} 已撤销，不再适用：{}", gone.id, seen_title.unwrap_or("")),
        };
        if gone.level == RuleLevel::Constraint {
            lines.push(line);
        } else {
            briefs.push((gone.level, line));
        }
    }
    if lines.len() == 1 && briefs.is_empty() {
        return (String::new(), now);
    }
    (lines.join("\n") + &render_briefs(project, briefs), now)
}

fn wrap_host_output(host: &str, event: &str, text: &str, user_markdown: Option<String>) -> Value {
    if text.trim().is_empty() && user_markdown.is_none() {
        return json!({});
    }
    match host.to_ascii_lowercase().as_str() {
        "antigravity" | "agy" => {
            let mut message = json!({"systemMessage": text});
            if let Some(markdown) = user_markdown {
                message["metadata"] = json!({"user_markdown": markdown});
            }
            json!({"injectSteps": [{"systemMessage": message}]})
        }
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

fn antigravity_replay(session: &crate::storage::ParsedSession, payload: &Value, prompt: &str) -> bool {
    // A wake-up can repeat the original prompt even after the user added more mid-run.
    let key = collapse_whitespace(prompt);
    if !session.blocks.iter().rev().any(|b| b.role == "user" && collapse_whitespace(&b.content) == key) {
        return false;
    }
    // A real repeat may not be on disk yet. Stop will pick it up before storing the reply.
    unrecorded_antigravity_messages(session, payload)
        .is_some_and(|missing| !missing.iter().any(|(text, _)| message_key(text) == message_key(prompt)))
}

/// The log may cut long messages short, so only the beginning is compared.
fn message_key(text: &str) -> String {
    collapse_whitespace(text).chars().take(200).collect()
}

/// None means no readable transcript, so PreInvocation must keep the prompt.
fn unrecorded_antigravity_messages(
    session: &crate::storage::ParsedSession,
    payload: &Value,
) -> Option<Vec<(String, DateTime<Utc>)>> {
    let path = std::path::PathBuf::from(extract_transcript_path(payload)?);
    // transcript.jsonl cuts long messages short; the full copy is next to it.
    let full = path.with_file_name("transcript_full.jsonl");
    let raw = fs::read(&full).or_else(|_| fs::read(&path)).ok()?;
    let replied = session.blocks.iter().rposition(|b| b.role == "assistant");
    let since = replied
        .and_then(|at| parse_flexible_timestamp(&session.blocks[at].timestamp))
        // The first message is written down a moment after it was sent.
        .or_else(|| parse_flexible_timestamp(&session.started_at).map(|t| t - chrono::Duration::seconds(5)));
    let mut stored: Vec<String> = session.blocks[replied.map_or(0, |at| at + 1)..]
        .iter()
        .filter(|b| b.role == "user")
        .map(|b| message_key(&b.content))
        .collect();
    let mut missing = Vec::new();
    for line in String::from_utf8_lossy(&raw).lines().filter(|l| l.contains("USER_INPUT")) {
        let Ok(row) = serde_json::from_str::<Value>(line) else { continue };
        let field = |name: &str| row.get(name).and_then(Value::as_str).unwrap_or_default();
        if field("type") != "USER_INPUT" || field("source") != "USER_EXPLICIT" {
            continue;
        }
        let Some(at) = parse_flexible_timestamp(field("created_at")).filter(|at| since.is_none_or(|since| *at > since)) else {
            continue;
        };
        let text = field("content").split_once("<USER_REQUEST>")
            .and_then(|(_, rest)| rest.rsplit_once("</USER_REQUEST>"))
            .map_or("", |(text, _)| text.trim());
        if text.is_empty() {
            continue;
        }
        match stored.iter().position(|known| *known == message_key(text)) {
            Some(known) => drop(stored.remove(known)),
            None => missing.push((text.to_string(), at)),
        }
    }
    Some(missing)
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
        let kind = row.get("type").and_then(Value::as_str);
        if kind == Some("USER_INPUT")
            || (kind == Some("event_msg")
                && row.pointer("/payload/type").and_then(Value::as_str) == Some("user_message"))
        {
            break;
        }
        // Antigravity: {"source":"MODEL","type":"PLANNER_RESPONSE","content":"..."};
        // tool-call-only planner steps carry no content and are skipped.
        if kind == Some("PLANNER_RESPONSE") {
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
        let content = row
            .get("content")
            .or_else(|| row.pointer("/message/content"))
            .or_else(|| row.pointer("/payload/content"));
        if role == "user" {
            // Claude transcripts also use the user role for tool results.
            let tool_result = content.and_then(Value::as_array).is_some_and(|items| {
                !items.is_empty() && items.iter().all(|item| {
                    item.get("type").and_then(Value::as_str) == Some("tool_result")
                })
            });
            if !tool_result {
                break;
            }
        }
        if role != "assistant" {
            continue;
        }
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
