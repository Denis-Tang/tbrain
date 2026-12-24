//! docs/MEMORY_RULES.md §4: what agents are shown, and when.
use std::fs;
use std::path::{Path, PathBuf};
use serde_json::json;
use tbrain_core::config::{ProjectConfig, RolePolicy, TbrainConfig};
use tbrain_core::hook::handle_hook;
use tbrain_core::ruleops::{apply_rule_request, RuleOp, RuleRequest, RuleScope};
use tbrain_core::storage::{LongTermRule, ProjectStore, Repeat, RuleLevel};

#[test]
fn principles_and_decisions_show_quotes_and_upgrade_seen_rules_once() {
    let fx = fixture();
    let store = ProjectStore::new(&fx.cfg.memory_root, "app", "App");
    store.ensure_initialized().unwrap();
    let mut meta = store.load_index_meta().unwrap();
    let repeated = Repeat { source_ref: "old".into(), quote: "中文".into(), evidence_at: String::new() };
    meta.rules = vec![
        LongTermRule { id: "R1".into(), text: "中文".into(), version: 3, repeats: vec![repeated],
            quote: Some(format!("  请\n  用\t{}末", "中".repeat(57))), ..Default::default() },
        LongTermRule { id: "R2".into(), text: "老原则".into(), ..Default::default() },
        LongTermRule { id: "R3".into(), text: "配色".into(), level: RuleLevel::Decision,
            quote: Some("先用蓝色".into()), ..Default::default() },
    ];
    store.write_index_and_meta(&meta).unwrap();
    let note = fx.hook("session_start", "old", &fx.main, "");
    assert!(note.contains(&format!("【长期原则】\n- R1 v3 中文 · 用户已重复纠正 1 次「请 用 {}…」", "中".repeat(56))), "{note}");
    assert!(note.contains("- R2 v1 老原则\n【决定"), "{note}");
    assert!(note.contains("已定背景") && note.contains("以用户现在说的为准"));
    assert!(note.contains("- R3 v1 配色「先用蓝色」"));
    let mut state = store.load_active_state().unwrap();
    let seen = state.by_host_key.get_mut("pi:old").unwrap().seen_rules.as_mut().unwrap();
    seen.retain(|r| r.level != RuleLevel::Decision);
    store.save_active_state(&state).unwrap();
    let next = || fx.hook("user_prompt", "old", &fx.main, "继续");
    let update = next();
    assert!(update.contains("新增 R3 v1 配色「先用蓝色」") && !update.contains("R1"));
    assert_eq!(next(), "");

    meta.rules[1].level = RuleLevel::Decision;
    meta.rules[1].version += 1;
    store.write_index_and_meta(&meta).unwrap();
    let update = next();
    assert!(update.contains("【决定") && update.contains("已修订 原 v1 → R2 v2 老原则") && !update.contains("不再作为"));
    assert_eq!(next(), "");
}

#[test]
fn startup_and_updates_share_one_budget_without_displacing_constraints() {
    let fx = fixture();
    let store = ProjectStore::new(&fx.cfg.memory_root, "app", "App");
    fx.hook("session_start", "watch", &fx.main, "");
    let mut meta = store.load_index_meta().unwrap();
    meta.rules.push(LongTermRule { id: "R1".into(), text: "禁上传".into(), level: RuleLevel::Constraint, ..Default::default() });
    for i in 2..=81 {
        meta.rules.push(LongTermRule { id: format!("R{i}"), text: format!("标题{i}"),
            level: if i <= 21 { RuleLevel::Principle } else { RuleLevel::Decision },
            quote: Some("字".repeat(60)), ..Default::default() });
    }
    store.write_index_and_meta(&meta).unwrap();
    for note in [fx.hook("user_prompt", "watch", &fx.main, "继续"), fx.hook("session_start", "new", &fx.main, "")] {
        assert!(note.contains("R1 v1 禁上传"));
        let section = note.split_once("【长期原则】").unwrap().1.split("\n用户提出").next().unwrap();
        assert!(section.contains("【决定") && section.contains("R81 v1 标题81") && !section.contains("字…"));
        assert!(section.chars().count() + "【长期原则】".chars().count() <= 4000);
        let remaining = 80 - section.matches(" v1 标题").count();
        assert!(remaining > 0 && section.contains(&format!("还有 {remaining} 条")) && section.contains("rules --project \"app\""));
    }
    assert_eq!(fx.hook("user_prompt", "watch", &fx.main, "继续"), "");
}

struct Fx {
    _tmp: tempfile::TempDir,
    cfg: TbrainConfig,
    main: PathBuf,
    linked: PathBuf,
}

#[test]
fn antigravity_child_conversations_never_record_tasks() {
    let fx = fixture();
    let run = |root: &str| {
        let payload = json!({"workspacePaths":[fx.main], "conversationId":"child", "rootConversationId":root, "lastUserInput":"整理资料"});
        handle_hook(&fx.cfg, "antigravity", "pre_invocation", &payload).unwrap()
    };
    assert_eq!(run("parent"), json!({}));
    assert!(!fx.cfg.memory_root.exists());
    assert_ne!(run("child"), json!({}));
    run("");
    let store = ProjectStore::new(&fx.cfg.memory_root, "app", "App");
    assert_eq!(store.load_index_meta().unwrap().sessions.len(), 1);
}

#[test]
fn antigravity_user_markdown_only_accompanies_startup_for_selected_folders() {
    let fx = fixture();
    fx.hook("user_prompt", "m", &fx.main, "用中文，配色用蓝色");
    fx.add("m", "用中文", "中文", RuleLevel::Principle, RuleScope::Project);
    fx.add("m", "蓝色", "配色", RuleLevel::Decision, RuleScope::Worktree);
    let hook = |host: &str, event: &str, id: &str, paths: Vec<&Path>, worker: bool| {
        let payload = json!({"workspacePaths":paths, "conversationId":id, "isSubagent":worker, "lastUserInput":"开始"});
        handle_hook(&fx.cfg, host, event, &payload).unwrap()
    };
    let start = |paths, worker| hook("antigravity", "session_start", "main", paths, worker);
    let out = start(vec![&fx.main], false);
    let msg = &out["injectSteps"][0]["systemMessage"];
    assert_eq!(msg["metadata"]["user_markdown"], "已载入 Tbrain 记忆：App · 2 条规则");
    let text = msg["systemMessage"].as_str().unwrap();
    assert!(text.contains("R2 v1 配色（仅本工作树）「蓝色」") && !text.contains("已载入"));
    let first = hook("antigravity", "pre_invocation", "other", vec![&fx.linked], false);
    assert_eq!(first["injectSteps"][0]["systemMessage"]["metadata"]["user_markdown"], "已载入 Tbrain 记忆：App · 1 条规则");
    assert_eq!(hook("antigravity", "pre_invocation", "main", vec![&fx.main], false), json!({}));
    fx.add("m", "用中文", "补充", RuleLevel::Decision, RuleScope::Project);
    let update = hook("antigravity", "pre_invocation", "main", vec![&fx.main], false);
    assert!(update.to_string().contains("R3") && !update.to_string().contains("metadata"));
    let other = fx._tmp.path();
    assert_eq!(start(vec![other], false), json!({"injectSteps":[{"systemMessage":{"systemMessage":"",
        "metadata":{"user_markdown":"这个文件夹没有登记到 Tbrain，这次对话不会用到记忆，也不会保存。"}}}]}));
    assert_eq!(start(vec![], false), json!({}));
    assert_eq!(start(vec![other], true), json!({}));
    assert_eq!(hook("antigravity", "pre_invocation", "none", vec![other], false), json!({}));
    assert!(!start(vec![&fx.main], true).to_string().contains("metadata"));
    assert!(!hook("pi", "session_start", "p", vec![&fx.main], false).to_string().contains("metadata"));
}

/// A registered repository at `main` with a linked worktree `linked` beside it.
fn fixture() -> Fx {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let main = root.join("app");
    let admin = main.join(".git").join("worktrees").join("app-v2");
    fs::create_dir_all(&admin).unwrap();
    fs::write(main.join(".git").join("HEAD"), "ref: refs/heads/main\n").unwrap();
    fs::write(admin.join("commondir"), "../..\n").unwrap();
    fs::write(admin.join("HEAD"), "ref: refs/heads/feat\n").unwrap();
    let linked = root.join("app-v2");
    fs::create_dir_all(&linked).unwrap();
    fs::write(linked.join(".git"), format!("gitdir: {}\n", admin.display())).unwrap();
    let cfg = TbrainConfig {
        memory_root: root.join("memory"),
        projects: vec![ProjectConfig { id: "app".into(), name: "App".into(), paths: vec![main.display().to_string()] }],
        role_policy: RolePolicy { ignore_subprocesses: false, ..Default::default() },
        ..Default::default()
    };
    Fx { _tmp: tmp, cfg, main, linked }
}

impl Fx {
    fn hook(&self, event: &str, session: &str, cwd: &Path, prompt: &str) -> String {
        let payload = serde_json::json!({"cwd": cwd.display().to_string(), "session_id": session, "prompt": prompt});
        let out = handle_hook(&self.cfg, "pi", event, &payload).unwrap();
        out["additionalContext"].as_str().unwrap_or_default().to_string()
    }

    fn flag(&self, session: &str, op: RuleOp, edit: impl FnOnce(&mut RuleRequest)) {
        let mut req = RuleRequest {
            project_id: "app".into(),
            host_key: format!("pi:{session}"),
            op,
            quote: None,
            block: None,
            reuse_evidence: false,
            level: None,
            scope: None,
            title: None,
            target: None,
            base_version: None,
            cwd: None,
        };
        edit(&mut req);
        apply_rule_request(&self.cfg, &req).unwrap();
    }

    fn add_as(&self, host_key: &str, quote: &str, title: &str) {
        self.flag("", RuleOp::Add, |r| {
            r.host_key = host_key.into();
            r.quote = Some(quote.into());
            r.title = Some(title.into());
            r.level = Some(RuleLevel::Constraint);
            r.scope = Some(RuleScope::Project);
        });
    }

    fn add(&self, session: &str, quote: &str, title: &str, level: RuleLevel, scope: RuleScope) {
        self.flag(session, RuleOp::Add, |r| {
            r.quote = Some(quote.into());
            r.title = Some(title.into());
            r.level = Some(level);
            r.scope = Some(scope);
        });
    }
}

// S04, S13, S18, S19
#[test]
fn sessions_see_their_own_scope_and_only_what_changed() {
    let fx = fixture();
    let (main, linked) = (fx.main.clone(), fx.linked.clone());
    assert!(fx.hook("session_start", "m", &main, "").contains("【项目硬约束】必须遵守，以用户原话为准：暂无。"));
    assert!(fx.hook("session_start", "w", &linked, "").contains("暂无"));

    // S18: no rule changed, nothing injected.
    assert_eq!(fx.hook("user_prompt", "m", &main, "以后这个项目禁止使用任何外部 API。"), "");
    fx.add("m", "禁止使用任何外部 API", "禁止外部 API", RuleLevel::Constraint, RuleScope::Project);
    let note = fx.hook("user_prompt", "w", &linked, "这个工作树里先关掉缓存。");
    assert!(note.contains("新增 R1 v1 禁止外部 API（全项目）"), "{note}");
    assert!(note.contains("原话：「以后这个项目禁止使用任何外部 API。」"), "{note}");
    fx.add("w", "先关掉缓存", "本工作树关缓存", RuleLevel::Constraint, RuleScope::Worktree);

    // S13: the worktree rule stays out of the main worktree.
    let note = fx.hook("user_prompt", "m", &main, "继续。");
    assert!(note.contains("新增 R1") && !note.contains("R2"), "{note}");
    assert_eq!(fx.hook("user_prompt", "m", &main, "好的。"), "");
    let note = fx.hook("user_prompt", "w", &linked, "好。");
    assert!(note.contains("新增 R2 v1 本工作树关缓存（仅本工作树）"), "{note}");
    assert!(fx.hook("session_start", "m2", &main, "").contains("R1 v1 禁止外部 API") );
    assert!(!fx.hook("session_start", "m3", &main, "").contains("R2"));

    // S19: R1 narrowed to the linked worktree disappears from the main one, with notice.
    fx.hook("user_prompt", "w", &linked, "外部 API 的限制只在这个工作树里保留。");
    fx.flag("w", RuleOp::Supersede, |r| {
        r.target = Some("R1".into());
        r.base_version = Some(1);
        r.quote = Some("外部 API 的限制只在这个工作树里保留".into());
        r.scope = Some(RuleScope::Worktree);
        r.title = Some("W1 专用：禁止外部 API".into());
    });
    let note = fx.hook("user_prompt", "m", &main, "继续。");
    // The main worktree is told with the title it saw, not the one written for W1.
    assert!(note.contains("R1 已不再适用于本工作树：禁止外部 API") && !note.contains("W1 专用"), "{note}");

    // The worktree that narrowed R1 is told about the new version on its next turn.
    let note = fx.hook("user_prompt", "w", &linked, "缓存那条不要了。");
    assert!(note.contains("- 已修订 原 v1 → R1 v2 W1 专用：禁止外部 API（仅本工作树）"), "{note}");

    // S04: a retirement is announced once to sessions that had seen the rule.
    fx.flag("w", RuleOp::Retire, |r| {
        r.target = Some("R2".into());
        r.base_version = Some(1);
        r.quote = Some("缓存那条不要了".into());
    });
    let note = fx.hook("user_prompt", "w", &linked, "继续。");
    assert!(note.contains("R2 已撤销，不再适用：本工作树关缓存"), "{note}");
    assert_eq!(fx.hook("user_prompt", "w", &linked, "好。"), "");
}

#[test]
fn compaction_names_rules_that_went_away_and_a_moved_session_follows_its_worktree() {
    let fx = fixture();
    let (main, linked) = (fx.main.clone(), fx.linked.clone());
    fx.hook("user_prompt", "a", &main, "以后禁止使用外部 API。");
    fx.add("a", "禁止使用外部 API", "禁止外部 API", RuleLevel::Constraint, RuleScope::Project);
    fx.hook("user_prompt", "w", &linked, "这个工作树里不许改数据库表结构。");
    fx.add("w", "不许改数据库表结构", "本工作树禁改表结构", RuleLevel::Constraint, RuleScope::Worktree);
    assert!(fx.hook("session_start", "m", &main, "").contains("R1 v1 禁止外部 API"));

    // Session m moves into the linked worktree: its constraints now apply.
    let note = fx.hook("user_prompt", "m", &linked, "去另一个工作树看看。");
    assert!(note.contains("新增 R2 v1 本工作树禁改表结构"), "{note}");

    // R1 is retired elsewhere; after m's context is compacted the full note says so.
    fx.hook("user_prompt", "a", &main, "外部 API 的限制取消。");
    fx.flag("a", RuleOp::Retire, |r| {
        r.target = Some("R1".into());
        r.base_version = Some(1);
        r.quote = Some("外部 API 的限制取消".into());
    });
    let note = fx.hook("session_start", "m", &linked, "");
    assert!(note.contains("R1 已撤销，不再适用：禁止外部 API"), "{note}");
    assert!(note.contains("R2 v1 本工作树禁改表结构"), "{note}");
}

// S16
#[test]
fn constraints_beyond_the_budget_are_listed_newest_first_not_dropped() {
    let fx = fixture();
    let main = fx.main.clone();
    for i in 1..=15 {
        let text = format!("第{i}条：{}必须遵守。", "这是一段很长的约束说明，".repeat(20));
        fx.hook("user_prompt", "m", &main, &text);
        fx.add("m", &format!("第{i}条"), &format!("约束{i}"), RuleLevel::Constraint, RuleScope::Project);
    }
    let note = fx.hook("session_start", "fresh", &main, "");
    let full = note.find("- R15 v1 约束15").unwrap();
    assert!(note[full..].starts_with("- R15 v1 约束15（全项目）\n  原话：「第15条"), "{note}");
    let rest = note.find("条硬约束因篇幅未展开原话").expect("overflow listed");
    assert!(note[rest..].contains("- R1 v1 约束1（全项目）原话 `"), "{note}");
    for i in 1..=15 {
        assert!(note.contains(&format!("R{i} v1 约束{i}（")), "R{i} missing");
    }
}

// S17
#[test]
fn subagents_see_constraints_and_write_nothing() {
    let fx = fixture();
    let main = fx.main.clone();
    let worker = serde_json::json!({"cwd": main.display().to_string(), "session_id": "sub", "isSubagent": true});
    assert_eq!(handle_hook(&fx.cfg, "pi", "session_start", &worker).unwrap(), serde_json::json!({}));
    fx.hook("user_prompt", "m", &main, "所有接口必须鉴权。");
    fx.add("m", "所有接口必须鉴权", "接口鉴权", RuleLevel::Constraint, RuleScope::Project);
    let store = ProjectStore::new(&fx.cfg.memory_root, "app", "App");
    let before = store.load_active_state().unwrap().by_host_key.len();
    let out = handle_hook(&fx.cfg, "pi", "session_start", &worker).unwrap();
    let note = out["additionalContext"].as_str().unwrap();
    assert!(note.contains("当前为子任务") && note.contains("R1 v1 接口鉴权"), "{note}");
    assert_eq!(store.load_active_state().unwrap().by_host_key.len(), before);
}

// S25, S26
#[test]
fn host_notices_are_not_stored_and_mid_run_messages_are() {
    let fx = fixture();
    let main = fx.main.clone();
    let send = |event: &str, prompt: &str| {
        let payload = serde_json::json!({"cwd": main.display().to_string(), "session_id": "c", "prompt": prompt});
        handle_hook(&fx.cfg, "claude", event, &payload).unwrap()
    };
    send("session_start", "");
    send("user_prompt", "以后都用中文。");
    let note = "<task-notification>\n<task-id>b1</task-id>\n</task-notification>";
    assert_eq!(send("user_prompt", note), serde_json::json!({}));
    send("user_prompt", &format!("{note}\n这个先停掉"));

    let store = ProjectStore::new(&fx.cfg.memory_root, "app", "App");
    fx.add_as("claude:c", "以后都用中文", "用中文");
    assert_eq!(send("user_message", "拿不准的不准开工"), serde_json::json!({}), "nothing can be injected mid-run");
    assert!(send("user_prompt", "继续").to_string().contains("R1"), "the change is still delivered at the next turn");
    let rel = store.load_index_meta().unwrap().sessions[0].raw_rel_path.clone();
    let session = tbrain_core::storage::read_and_parse_session(&store.root.join(rel)).unwrap();
    let said: Vec<_> = session.blocks.iter().map(|b| b.content.lines().last().unwrap()).collect();
    assert_eq!(said, ["以后都用中文。", "这个先停掉", "拿不准的不准开工", "继续"]);
}

// S27: files written by 2.7.1 and earlier.
#[test]
fn notices_stored_by_older_versions_are_recognised_on_read() {
    use tbrain_core::read::{list_sessions, read_memory, ListRequest, ReadRequest};
    use tbrain_core::search::{search_memory, SearchRequest};
    let fx = fixture();
    let store = ProjectStore::new(&fx.cfg.memory_root, "app", "App");
    let note = "<task-notification>\n<summary>编译完成</summary>\n</task-notification>";
    let now = chrono::Utc::now();
    for text in ["先编译一下", note] {
        store.append_message("claude", "old", "user", text, now).unwrap();
    }
    store.append_message("claude", "old", "assistant", "编译完成了", now).unwrap();
    let file = store.root.join(&store.load_index_meta().unwrap().sessions[0].raw_rel_path);
    let before = fs::read(&file).unwrap();

    let info = &list_sessions(&store, &ListRequest::default()).unwrap().sessions[0];
    assert_eq!((info.total_blocks, info.user_blocks, info.assistant_blocks), (3, 1, 1));
    let found = search_memory(&store, &SearchRequest { query: "编译".into(), vector: "off".into(), ..Default::default() }).unwrap();
    let text = serde_json::to_string(&found).unwrap();
    assert!(!text.contains("task-notification"), "{text}");
    let read = |role: &str| {
        let target = info.session_id.clone();
        read_memory(&store, &ReadRequest { target, role: role.into(), ..Default::default() }).unwrap().content
    };
    assert!(!read("user").contains("编译完成"));
    assert!(read("all").contains("编译完成</summary>"), "nothing is hidden from a full read");
    assert_eq!(fs::read(&file).unwrap(), before, "stored words never change");
}
