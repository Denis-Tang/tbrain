//! docs/MEMORY_RULES.md cases for writing rules through `tbrain flag`.
use chrono::{TimeZone, Utc};
use std::fs;
use std::path::PathBuf;
use tbrain_core::config::TbrainConfig;
use tbrain_core::gitinfo::Worktree;
use tbrain_core::reindex::{reindex, Mode};
use tbrain_core::ruleops::{apply_rule_request, evidence_excerpt, RuleOp, RuleRequest, RuleScope};
use tbrain_core::storage::{read_and_parse_session, LongTermRule, ProjectStore, RuleLevel};

struct Fx {
    _tmp: tempfile::TempDir,
    cfg: TbrainConfig,
    store: ProjectStore,
    clock: std::cell::Cell<u32>,
}

fn fixture() -> Fx {
    let tmp = tempfile::tempdir().unwrap();
    let mut cfg = TbrainConfig::default();
    cfg.memory_root = tmp.path().join("memory");
    let project = cfg.upsert_project("Demo".into(), vec![tmp.path().join("repo").display().to_string()]);
    let store = ProjectStore::new(&cfg.memory_root, &project.id, &project.name);
    Fx { _tmp: tmp, cfg, store, clock: std::cell::Cell::new(0) }
}

impl Fx {
    /// A user message in `session`; each call is one minute after the previous one.
    fn say(&self, session: &str, text: &str) -> String {
        self.say_in(session, text, None)
    }

    fn say_in(&self, session: &str, text: &str, origin: Option<&Worktree>) -> String {
        let minute = self.clock.get() + 1;
        self.clock.set(minute);
        let at = Utc.with_ymd_and_hms(2026, 12, 1, 8, 0, 0).unwrap() + chrono::Duration::minutes(minute.into());
        let block = self
            .store
            .append_message_from("codex", session, "user", text, at, origin)
            .unwrap()
            .unwrap();
        block.timestamp
    }

    fn req(&self, session: &str, op: RuleOp) -> RuleRequest {
        RuleRequest {
            project_id: self.cfg.projects[0].id.clone(),
            host_key: format!("codex:{session}"),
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
        }
    }

    fn add(&self, session: &str, quote: &str, title: &str, level: RuleLevel) -> LongTermRule {
        let mut req = self.req(session, RuleOp::Add);
        req.quote = Some(quote.into());
        req.title = Some(title.into());
        req.level = Some(level);
        req.scope = Some(RuleScope::Project);
        apply_rule_request(&self.cfg, &req).unwrap().rule
    }

    fn supersede(&self, session: &str, target: &str, base: u32, quote: &str, title: &str) -> anyhow::Result<LongTermRule> {
        let mut req = self.req(session, RuleOp::Supersede);
        req.target = Some(target.into());
        req.base_version = Some(base);
        req.quote = Some(quote.into());
        req.title = Some(title.into());
        apply_rule_request(&self.cfg, &req).map(|o| o.rule)
    }

    fn retire(&self, session: &str, target: &str, base: u32, quote: &str) -> anyhow::Result<()> {
        let mut req = self.req(session, RuleOp::Retire);
        req.target = Some(target.into());
        req.base_version = Some(base);
        req.quote = Some(quote.into());
        apply_rule_request(&self.cfg, &req).map(|_| ())
    }

    fn rule(&self, id: &str) -> Option<LongTermRule> {
        self.store.load_index_meta().unwrap().rules.into_iter().find(|r| r.id == id)
    }

    fn change_lines(&self, session: &str) -> Vec<String> {
        let state = self.store.load_active_state().unwrap();
        let rec = &state.by_host_key[&format!("codex:{session}")];
        read_and_parse_session(&self.store.root.join(&rec.session_rel_path)).unwrap().change_lines
    }
}

fn session_path(fx: &Fx, session: &str) -> String {
    let state = fx.store.load_active_state().unwrap();
    state.by_host_key[&format!("codex:{session}")].session_rel_path.replace('\\', "/")
}

// S01
#[test]
fn a_new_constraint_is_active_at_once_with_its_message_as_evidence() {
    let fx = fixture();
    let at = fx.say("a", "以后这个项目禁止使用任何外部 API。");
    let rule = fx.add("a", "禁止使用任何外部 API", "禁止外部 API", RuleLevel::Constraint);
    assert_eq!((rule.id.as_str(), rule.version, rule.level), ("R1", 1, RuleLevel::Constraint));
    assert_eq!(rule.source_ref, format!("{}#U1", session_path(&fx, "a")));
    assert_eq!(rule.evidence_at.as_deref(), Some(at.as_str()));
    assert_eq!(rule.worktree, None);
    assert_eq!(fx.rule("R1"), Some(rule));
    assert!(fx.change_lines("a").iter().any(|l| l.starts_with("- [DECISION] ") && l.contains(r#""action":"add""#)));
}

fn three_constraints(fx: &Fx) {
    fx.say("a", "以后禁止使用外部 API。");
    fx.add("a", "禁止使用外部 API", "禁止外部 API", RuleLevel::Constraint);
    fx.say("a", "所有功能必须本地运行。");
    fx.add("a", "必须本地运行", "必须本地运行", RuleLevel::Constraint);
    fx.say("a", "禁止上传用户原始数据。");
    fx.add("a", "禁止上传用户原始数据", "禁传原始数据", RuleLevel::Constraint);
}

// S02, S03
#[test]
fn a_partial_relaxation_keeps_the_whole_message_and_leaves_other_rules_alone() {
    let fx = fixture();
    three_constraints(&fx);
    fx.say("b", "之前禁止使用外部 API 的限制放开吧，可以使用地图 API，但是用户原始数据还是不能上传。");
    let r1 = fx.supersede("b", "R1", 1, "可以使用地图 API", "仅放开地图 API").unwrap();
    assert_eq!(r1.version, 2);
    assert_eq!(r1.source_ref, format!("{}#U1", session_path(&fx, "b")));
    let (shown, cut) = evidence_excerpt(&fx.store, &r1, 300);
    assert!(!cut && shown.contains("但是用户原始数据还是不能上传"), "{shown}");
    assert_eq!(fx.rule("R2").unwrap().version, 1);
    assert_eq!(fx.rule("R3").unwrap().version, 1);
    let meta = fx.store.load_index_meta().unwrap();
    assert!(meta.retired_rules.iter().any(|r| r.id == "R1" && r.version == 1));

    // S03: a module exception has no expiry; later activity leaves it in force.
    fx.say("c", "这个数据分析模块就用 Python 写吧。");
    fx.supersede("c", "R2", 1, "这个数据分析模块就用 Python 写吧", "数据分析模块例外：Python").unwrap();
    fx.say("c", "继续做别的。");
    fx.add("c", "继续做别的", "无关决定", RuleLevel::Decision);
    let r2 = fx.rule("R2").unwrap();
    assert_eq!((r2.version, r2.text.as_str()), (2, "数据分析模块例外：Python"));
}

// S04
#[test]
fn a_retired_rule_leaves_the_active_set_and_keeps_its_history() {
    let fx = fixture();
    three_constraints(&fx);
    fx.say("b", "之前那个必须本地运行的限制取消了。");
    fx.retire("b", "R2", 1, "必须本地运行的限制取消了").unwrap();
    assert!(fx.rule("R2").is_none());
    let meta = fx.store.load_index_meta().unwrap();
    let retired = meta.retired_rules.iter().find(|r| r.id == "R2").unwrap();
    assert!(retired.reason.as_deref().unwrap().contains("必须本地运行的限制取消了"));
}

// S05
#[test]
fn a_stale_version_changes_nothing_and_leaves_conflict_evidence() {
    let fx = fixture();
    three_constraints(&fx);
    fx.say("x", "外部 API 只允许地图。");
    fx.say("y", "外部 API 全部放开。");
    fx.supersede("x", "R1", 1, "外部 API 只允许地图", "只允许地图 API").unwrap();
    let error = fx.supersede("y", "R1", 1, "外部 API 全部放开", "外部 API 全部放开").unwrap_err();
    assert!(error.to_string().contains("R1 已是 v2"), "{error}");
    assert!(error.to_string().contains("外部 API 只允许地图"), "{error}");
    let r1 = fx.rule("R1").unwrap();
    assert_eq!((r1.version, r1.text.as_str()), (2, "只允许地图 API"));
    let lines = fx.change_lines("y");
    assert!(lines.iter().any(|l| l.starts_with("- [CONFLICT] ")), "{lines:?}");
    assert!(!lines.iter().any(|l| l.starts_with("- [DECISION] ")));
}

// S08, S09, S10
#[test]
fn bad_evidence_or_targets_are_rejected_without_writing() {
    let fx = fixture();
    fx.say("a", "以后都用 pwsh。");
    fx.store
        .append_message("codex", "a", "assistant", "好的，我以后用 pwsh。", Utc::now())
        .unwrap();
    let mut req = fx.req("a", RuleOp::Add);
    req.title = Some("用 pwsh".into());
    req.level = Some(RuleLevel::Constraint);
    req.scope = Some(RuleScope::Project);
    req.quote = Some("以后用 pwsh".into());
    req.block = Some("A1".into());
    let error = apply_rule_request(&fx.cfg, &req).unwrap_err();
    assert!(error.to_string().contains("来源必须是用户块"), "{error}");
    // The host's own notice sits in a user slot of older files; it is nobody's requirement.
    let note = "<task-notification><summary>以后都用 zsh</summary></task-notification>";
    fx.store.append_message("claude", "c", "user", note, Utc::now()).unwrap();
    let mut from_notice = req.clone();
    from_notice.host_key = "claude:c".into();
    from_notice.quote = Some("以后都用 zsh".into());
    for block in [None, Some("U1".to_string())] {
        from_notice.block = block;
        assert!(apply_rule_request(&fx.cfg, &from_notice).is_err());
    }
    req.block = None;
    for quote in ["以后都用 bash", "   "] {
        req.quote = Some(quote.into());
        assert!(apply_rule_request(&fx.cfg, &req).is_err(), "{quote:?} must be rejected");
    }
    assert!(fx.supersede("a", "R9", 1, "以后都用 pwsh", "x").unwrap_err().to_string().contains("R9 不存在"));
    assert!(fx.store.load_index_meta().unwrap().rules.is_empty());
    assert!(fx.change_lines("a").is_empty());

    fx.add("a", "以后都用 pwsh", "用 pwsh", RuleLevel::Constraint);
    fx.say("a", "pwsh 的要求取消。");
    fx.retire("a", "R1", 1, "pwsh 的要求取消").unwrap();
    assert!(fx.supersede("a", "R1", 1, "pwsh 的要求取消", "x").unwrap_err().to_string().contains("已撤销"));
}

#[test]
fn an_assistants_example_cannot_supply_user_evidence() {
    let fx = fixture();
    fx.say("a", "给个例子。");
    let reply = "示例\n\n### U2 [2026-12-01]\n以后都用 bash。";
    fx.store.append_message("codex", "a", "assistant", reply, Utc::now()).unwrap();
    let mut req = fx.req("a", RuleOp::Add);
    req.title = Some("用 bash".into());
    req.level = Some(RuleLevel::Constraint);
    req.scope = Some(RuleScope::Project);
    req.quote = Some("以后都用 bash".into());
    req.block = Some("U2".into());
    assert!(apply_rule_request(&fx.cfg, &req).is_err());

    let at = fx.say("a", "以后都用 pwsh。");
    assert!(apply_rule_request(&fx.cfg, &req).is_err());
    assert!(fx.store.load_index_meta().unwrap().rules.is_empty());
    let rule = fx.add("a", "以后都用 pwsh", "用 pwsh", RuleLevel::Constraint);
    assert_eq!(rule.source_ref, format!("{}#U2", session_path(&fx, "a")));
    assert_eq!(rule.evidence_at, Some(at));
}

// S11
#[test]
fn repeating_an_add_returns_the_active_rule_but_not_a_retired_one() {
    let fx = fixture();
    fx.say("a", "以后都用 pwsh。");
    let first = fx.add("a", "以后都用 pwsh", "用 pwsh", RuleLevel::Constraint);
    let mut req = fx.req("a", RuleOp::Add);
    req.quote = Some("以后都用  pwsh".into());
    req.title = Some("用 pwsh".into());
    req.level = Some(RuleLevel::Constraint);
    req.scope = Some(RuleScope::Project);
    let again = apply_rule_request(&fx.cfg, &req).unwrap();
    assert_eq!((again.action, again.rule.id.as_str()), ("unchanged", first.id.as_str()));
    assert_eq!(fx.store.load_index_meta().unwrap().rules.len(), 1);
    let mut other_level = req.clone();
    other_level.level = Some(RuleLevel::Decision);
    let error = apply_rule_request(&fx.cfg, &other_level).unwrap_err().to_string();
    assert!(error.contains("--op supersede --target R1"), "{error}");

    fx.say("a", "pwsh 那条不要了。");
    fx.retire("a", "R1", 1, "pwsh 那条不要了").unwrap();
    req.block = Some("U1".into());
    let error = apply_rule_request(&fx.cfg, &req).unwrap_err().to_string();
    assert!(error.contains("R1 v1") && error.contains("已撤销"), "{error}");
    fx.say("a", "还是恢复吧，以后都用 pwsh。");
    req.block = None;
    let fresh = apply_rule_request(&fx.cfg, &req).unwrap();
    assert_eq!((fresh.action, fresh.rule.id.as_str()), ("add", "R2"));
}

// S12
#[test]
fn rebuilding_from_session_markdown_gives_the_same_rules() {
    let fx = fixture();
    fx.say("a", "脚本统一用 pwsh。");
    fx.add("a", "脚本统一用 pwsh", "脚本用 pwsh", RuleLevel::Constraint);
    fx.say("b", "改成脚本用 pwsh -NoProfile。");
    fx.supersede("b", "R1", 1, "脚本用 pwsh -NoProfile", "脚本用 pwsh -NoProfile").unwrap();
    fx.say("a", "再补一句：禁止调用 powershell.exe。");
    fx.supersede("a", "R1", 2, "禁止调用 powershell.exe", "pwsh -NoProfile，禁用 powershell.exe").unwrap();
    fx.say("a", "另外文档用中文。");
    fx.add("a", "文档用中文", "文档用中文", RuleLevel::Principle);
    fx.say("b", "文档语言的要求不要了。");
    fx.retire("b", "R2", 1, "文档语言的要求不要了").unwrap();

    let before = fx.store.load_index_meta().unwrap();
    assert_eq!(fx.rule("R1").unwrap().version, 3);
    fs::remove_file(fx.store.index_meta_path()).unwrap();
    fs::remove_file(fx.store.index_path()).unwrap();
    reindex(&fx.store, Mode::Write).unwrap();
    let after = fx.store.load_index_meta().unwrap();
    assert_eq!(after.rules, before.rules);
    assert_eq!(after.retired_rules, before.retired_rules);
}

// S20, S22
#[test]
fn reused_evidence_fixes_scope_but_never_weakens_a_constraint() {
    let fx = fixture();
    let w1 = Worktree { top: PathBuf::from(r"D:\repo-exp"), common_dir: PathBuf::from(r"D:\repo\.git"), head: Some("exp".into()) };
    fx.say_in("w", "这个实验工作树里先关掉缓存。", Some(&w1));
    fx.add("w", "先关掉缓存", "关掉缓存", RuleLevel::Principle);
    fx.say("m", "查一下登录 500 的问题。");

    let mut req = fx.req("m", RuleOp::Supersede);
    req.target = Some("R1".into());
    req.base_version = Some(1);
    req.reuse_evidence = true;
    req.scope = Some(RuleScope::Worktree);
    let rule = apply_rule_request(&fx.cfg, &req).unwrap().rule;
    assert_eq!((rule.version, rule.text.as_str()), (2, "关掉缓存"));
    assert_eq!(rule.source_ref, format!("{}#U1", session_path(&fx, "w")));
    assert_eq!(rule.worktree.as_deref(), Some(r"D:\repo-exp"));
    assert!(fx.change_lines("m").iter().any(|l| l.contains(r#""reused_evidence":true"#)));

    // S22: a constraint cannot be retired, downgraded or narrowed on its old evidence.
    fx.say_in("w", "所有接口必须鉴权。", Some(&w1));
    fx.add("w", "所有接口必须鉴权", "接口必须鉴权", RuleLevel::Constraint);
    let mut weaken = fx.req("m", RuleOp::Retire);
    weaken.target = Some("R2".into());
    weaken.base_version = Some(1);
    weaken.reuse_evidence = true;
    let refuse = |req: &RuleRequest| {
        let error = apply_rule_request(&fx.cfg, req).unwrap_err().to_string();
        assert!(error.contains("R2 是硬约束"), "{error}");
    };
    refuse(&weaken);
    weaken.op = RuleOp::Supersede;
    weaken.level = Some(RuleLevel::Principle);
    refuse(&weaken);
    weaken.level = None;
    weaken.scope = Some(RuleScope::Worktree);
    refuse(&weaken);
    let mut same_block = fx.req("w", RuleOp::Retire);
    same_block.target = Some("R2".into());
    same_block.base_version = Some(1);
    same_block.block = Some("U2".into());
    same_block.quote = Some("所有接口必须鉴权".into());
    refuse(&same_block);
    weaken.scope = None;
    weaken.title = Some("所有接口都要鉴权".into());
    assert_eq!(apply_rule_request(&fx.cfg, &weaken).unwrap().rule.version, 2);
    assert_eq!(fx.rule("R2").unwrap().level, RuleLevel::Constraint);
}

// S21
#[test]
fn long_evidence_is_shown_as_a_window_around_the_quote() {
    let fx = fixture();
    let log = "ERROR 2026-12-01 timeout at step 42; ".repeat(9);
    fx.say("a", &format!("{log}可以使用地图 API，但是原始数据禁上传。"));
    let rule = fx.add("a", "可以使用地图 API", "地图 API 可用", RuleLevel::Constraint);
    let (shown, cut) = evidence_excerpt(&fx.store, &rule, 300);
    assert!(cut);
    assert!(shown.contains("但是原始数据禁上传"), "{shown}");
    assert!(shown.starts_with('…'));
}

#[test]
fn losing_only_index_md_keeps_rules_and_never_reuses_an_id() {
    let fx = fixture();
    fx.say("a", "以后都用 pwsh。");
    fx.add("a", "以后都用 pwsh", "用 pwsh", RuleLevel::Constraint);
    fs::remove_file(fx.store.index_path()).unwrap();
    fx.say("a", "文档用中文。");
    let second = fx.add("a", "文档用中文", "文档用中文", RuleLevel::Principle);
    assert_eq!(second.id, "R2");
    assert!(fx.rule("R1").is_some());
    assert!(fx.store.index_path().exists());
}

#[test]
fn search_marks_the_words_behind_an_old_rule_version_as_not_current() {
    use tbrain_core::search::{search_memory, SearchRequest};
    let fx = fixture();
    fx.say("a", "缓存 TTL 定为 300s。");
    fx.add("a", "缓存 TTL 定为 300s", "缓存 TTL 300s", RuleLevel::Decision);
    fx.say("b", "缓存 TTL 改成 600s。");
    fx.supersede("b", "R1", 1, "缓存 TTL 改成 600s", "缓存 TTL 600s").unwrap();
    let result = search_memory(&fx.store, &SearchRequest { query: "TTL".into(), ..Default::default() }).unwrap();
    let label = |session: &str| {
        let id = fx.store.load_active_state().unwrap().by_host_key[&format!("codex:{session}")].session_id.clone();
        result.hits.iter().find(|h| h.session_id == id).unwrap().windows[0].rule.clone().unwrap()
    };
    assert!(label("a").starts_with("规则 R1 v1 已被 v2 取代") && label("a").contains("不是现行要求"), "{}", label("a"));
    assert!(label("b").starts_with("规则 R1 v2 现行"), "{}", label("b"));
}

#[test]
fn a_superseded_label_never_lands_on_the_current_words_of_the_same_session() {
    use tbrain_core::search::{search_memory, SearchRequest};
    let fx = fixture();
    fx.say("a", "缓存 TTL 定为 300s。");
    fx.add("a", "缓存 TTL 定为 300s", "缓存 TTL 300s", RuleLevel::Decision);
    for i in 0..6 {
        fx.say("a", &format!("无关的讨论第 {i} 条，说的是界面配色。"));
    }
    fx.say("a", "缓存 TTL 改成 600s。");
    fx.supersede("a", "R1", 1, "缓存 TTL 改成 600s", "缓存 TTL 600s").unwrap();
    let result = search_memory(&fx.store, &SearchRequest { query: "600s".into(), ..Default::default() }).unwrap();
    let windows: Vec<_> = result.hits.iter().flat_map(|h| &h.windows).collect();
    assert!(windows.iter().any(|w| w.excerpt.contains("600s")), "{windows:?}");
    for w in windows.iter().filter(|w| !w.excerpt.contains("300s")) {
        assert!(!w.rule.as_deref().unwrap_or_default().contains("不是现行要求"), "{w:?}");
    }
}

// S06, S07
#[test]
fn evidence_keeps_its_own_time_and_an_unknown_session_is_refused() {
    let fx = fixture();
    fx.say("a", "第一轮。");
    let second = fx.say("a", "第二轮：以后都用 pwsh。");
    fx.say("a", "第三轮。");
    let mut req = fx.req("a", RuleOp::Add);
    req.block = Some("U2".into());
    req.quote = Some("以后都用 pwsh".into());
    req.title = Some("用 pwsh".into());
    req.level = Some(RuleLevel::Constraint);
    req.scope = Some(RuleScope::Project);
    let rule = apply_rule_request(&fx.cfg, &req).unwrap().rule;
    assert_eq!(rule.evidence_at.as_deref(), Some(second.as_str()));

    let mut stranger = req.clone();
    stranger.host_key = "codex:missing".into();
    stranger.title = Some("另一条".into());
    let error = apply_rule_request(&fx.cfg, &stranger).unwrap_err().to_string();
    assert!(error.contains("没有会话 codex:missing"), "{error}");
    assert_eq!(fx.store.load_index_meta().unwrap().rules.len(), 1);
}

// S24
#[test]
fn the_program_finds_the_message_that_holds_the_quote() {
    let fx = fixture();
    let first = fx.say("a", "以后都用 pwsh。");
    fx.say("a", "先看看日志。");
    let rule = fx.add("a", "以后都用 pwsh", "用 pwsh", RuleLevel::Constraint);
    assert_eq!(rule.source_ref, format!("{}#U1", session_path(&fx, "a")));
    assert_eq!(rule.evidence_at, Some(first));

    // Said twice: the latest one counts.
    fx.say("a", "文档用中文。");
    fx.say("a", "再说一遍，文档用中文。");
    let rule = fx.add("a", "文档用中文", "文档用中文", RuleLevel::Principle);
    assert!(rule.source_ref.ends_with("#U4"), "{}", rule.source_ref);

    // Two passages glued together, and a wrong block, are refused with a way out.
    let mut req = fx.req("a", RuleOp::Add);
    req.title = Some("x".into());
    req.level = Some(RuleLevel::Principle);
    req.scope = Some(RuleScope::Project);
    req.quote = Some("先看看日志。文档用中文。".into());
    let error = apply_rule_request(&fx.cfg, &req).unwrap_err().to_string();
    assert!(error.contains("4 条用户消息") && error.contains("不要改写或拼接"), "{error}");
    req.quote = Some("先看看日志".into());
    req.block = Some("U1".into());
    let error = apply_rule_request(&fx.cfg, &req).unwrap_err().to_string();
    assert!(error.contains("它在 U2"), "{error}");
}

// S22: finding older words must not become a way around the user.
#[test]
fn words_older_than_a_constraint_cannot_lift_it() {
    let fx = fixture();
    fx.say("a", "外部 API 先随便用。");
    fx.say("a", "以后禁止使用外部 API。");
    fx.add("a", "以后禁止使用外部 API", "禁止外部 API", RuleLevel::Constraint);
    let error = fx.retire("a", "R1", 1, "外部 API 先随便用").unwrap_err().to_string();
    assert!(error.contains("更早"), "{error}");
    assert!(fx.rule("R1").is_some());
}

// From the replay evaluation: a repeated correction must not add a twin rule.
#[test]
fn an_add_with_the_title_of_an_active_rule_is_refused() {
    let fx = fixture();
    fx.say("a", "禁止针对具体酒店写死逻辑。");
    fx.add("a", "禁止针对具体酒店写死逻辑", "禁止按酒店写死", RuleLevel::Constraint);
    fx.say("b", "你怎么又根据酒店名字写死了？我已经强调过很多次了。");
    let mut req = fx.req("b", RuleOp::Add);
    req.quote = Some("你怎么又根据酒店名字写死了".into());
    req.title = Some(" 禁止按酒店写死 ".into());
    req.level = Some(RuleLevel::Constraint);
    req.scope = Some(RuleScope::Project);
    let error = apply_rule_request(&fx.cfg, &req).unwrap_err().to_string();
    assert!(error.contains("已有同名规则 R1"), "{error}");
    assert_eq!(fx.store.load_index_meta().unwrap().rules.len(), 1);
}

impl Fx {
    fn repeat(&self, session: &str, target: &str, quote: &str) -> anyhow::Result<tbrain_core::ruleops::RuleOutcome> {
        let mut req = self.req(session, RuleOp::Repeat);
        req.target = Some(target.into());
        req.quote = Some(quote.into());
        apply_rule_request(&self.cfg, &req)
    }

    fn startup(&self, session: &str) -> String {
        let payload = serde_json::json!({ "cwd": self.cfg.projects[0].paths[0], "session_id": session });
        let mut cfg = self.cfg.clone();
        cfg.role_policy.ignore_subprocesses = false;
        let out = tbrain_core::hook::handle_hook(&cfg, "codex", "session_start", &payload).unwrap();
        out["hookSpecificOutput"]["additionalContext"].as_str().unwrap().to_string()
    }
}

// S30
#[test]
fn a_correction_said_again_is_counted_once_per_message() {
    let fx = fixture();
    three_constraints(&fx);
    fx.say("b", "我说过了，不要用外部 API！");
    let done = fx.repeat("b", "R1", "不要用外部 API").unwrap();
    assert_eq!((done.action, done.rule.version, done.rule.repeats.len()), ("repeat", 1, 1));
    assert_eq!(done.rule.repeats[0].source_ref, format!("{}#U1", session_path(&fx, "b")));
    let again = fx.repeat("b", "R1", "我说过了").unwrap();
    assert_eq!((again.action, again.rule.repeats.len()), ("unchanged", 1));

    // The rule's own evidence, or anything older, is not a repetition.
    assert!(fx.repeat("a", "R1", "禁止使用外部 API").unwrap_err().to_string().contains("原依据"));
    assert!(fx.repeat("a", "R3", "必须本地运行").is_err());
    assert!(fx.repeat("b", "R9", "不要用外部 API").is_err());
    let mut changes = fx.req("b", RuleOp::Repeat);
    changes.target = Some("R1".into());
    changes.quote = Some("不要用外部 API".into());
    changes.title = Some("新标题".into());
    assert!(apply_rule_request(&fx.cfg, &changes).is_err());
    assert_eq!(fx.rule("R1").unwrap().repeats.len(), 1);
}

// S31
#[test]
fn repeated_corrections_survive_a_revision_and_lead_the_startup_note() {
    let fx = fixture();
    three_constraints(&fx);
    for session in ["b", "c"] {
        assert!(!fx.startup("early").contains("动手前先逐条核对"));
        fx.say(session, "怎么又调外部 API 了？");
        fx.repeat(session, "R1", "又调外部 API").unwrap();
    }
    fx.say("d", "外部 API 一律不许用，测试里也不行。");
    fx.supersede("d", "R1", 1, "测试里也不行", "禁止外部 API，含测试").unwrap();
    assert_eq!(fx.rule("R1").unwrap().repeats.len(), 2);

    let note = fx.startup("e");
    let (first, other) = (note.find("- R1 v2").unwrap(), note.find("- R3 v1").unwrap());
    assert!(first < other, "{note}");
    assert!(note.contains("用户已重复纠正 2 次") && note.contains("动手前先逐条核对"), "{note}");

    let before = fx.store.load_index_meta().unwrap();
    fs::remove_file(fx.store.index_meta_path()).unwrap();
    reindex(&fx.store, Mode::Write).unwrap();
    assert_eq!(fx.store.load_index_meta().unwrap().rules, before.rules);
}

// S28
#[test]
fn a_broken_index_is_rebuilt_and_the_broken_file_kept() {
    let fx = fixture();
    three_constraints(&fx);
    fx.say("b", "本地运行这条撤掉吧。");
    fx.retire("b", "R2", 1, "本地运行这条撤掉吧").unwrap();
    let healthy = fx.store.load_index_meta().unwrap();
    for (i, broken) in [Some(""), Some("{\"rules\": [{\"id\""), None, Some("{}")].into_iter().enumerate() {
        match broken {
            Some(text) => fs::write(fx.store.index_meta_path(), text).unwrap(),
            None => fs::remove_file(fx.store.index_meta_path()).unwrap(),
        }
        // Reading alone already sees the rules; it writes nothing.
        assert_eq!(fx.store.load_index_meta().unwrap().rules, healthy.rules);
        let note = fx.startup(&format!("new{i}"));
        assert!(note.contains("- R1 v1") && note.contains("- R3 v1") && !note.contains("- R2"), "{note}");
        let stored: tbrain_core::storage::IndexMeta =
            serde_json::from_slice(&fs::read(fx.store.index_meta_path()).unwrap()).unwrap();
        assert_eq!((&stored.rules, &stored.retired_rules), (&healthy.rules, &healthy.retired_rules));
        assert_eq!(stored.sessions.len(), healthy.sessions.len() + i + 1);
    }
    let kept = fs::read_dir(fx.store.root.join("state")).unwrap()
        .filter(|f| f.as_ref().unwrap().file_name().to_string_lossy().starts_with("index_meta.json.bad-"))
        .count();
    assert_eq!(kept, 3);

    // 2.7.1 replaced an unreadable index by one holding only the newest session.
    let mut lost = fx.store.load_index_meta().unwrap();
    lost.sessions.truncate(1);
    lost.rules.clear();
    lost.retired_rules.clear();
    fs::write(fx.store.index_meta_path(), serde_json::to_vec(&lost).unwrap()).unwrap();
    assert!(fx.startup("after 2.7.1").contains("- R1 v1"));
    let healed = fx.store.load_index_meta().unwrap();
    assert_eq!((&healed.rules, healed.sessions.len()), (&healthy.rules, healthy.sessions.len() + 5));
}

// S29
#[test]
fn one_damaged_decision_does_not_take_the_others_down() {
    let fx = fixture();
    three_constraints(&fx);
    fx.say("b", "提交信息用英文。");
    fx.add("b", "提交信息用英文", "提交信息用英文", RuleLevel::Constraint);
    let path = fx.store.root.join(session_path(&fx, "b"));
    let raw = fs::read_to_string(&path).unwrap();
    fs::write(&path, raw.replace("- [DECISION] {", "- [DECISION] {{手改坏了")).unwrap();
    fs::remove_file(fx.store.index_meta_path()).unwrap();
    fx.say("b", "继续。");
    let ids: Vec<_> = fx.store.load_index_meta().unwrap().rules.into_iter().map(|r| r.id).collect();
    assert_eq!(ids, ["R1", "R2", "R3"]);
    let error = format!("{:#}", reindex(&fx.store, Mode::Check).err().unwrap());
    assert!(error.contains(path.file_name().unwrap().to_str().unwrap()), "{error}");
    // The damaged line held R4: a new rule must not take its number.
    assert_eq!(fx.add("b", "继续", "继续推进", RuleLevel::Constraint).id, "R5");
}

/// Damages the decision line of `session` that holds `needle` and loses the index.
fn damage(fx: &Fx, session: &str, needle: &str) -> PathBuf {
    let path = fx.store.root.join(session_path(fx, session));
    let raw = fs::read_to_string(&path).unwrap();
    let lines: Vec<_> = raw.lines().map(|l| {
        if l.starts_with("- [DECISION]") && l.contains(needle) { l.replace("[DECISION] {", "[DECISION] {{") } else { l.to_string() }
    }).collect();
    assert_ne!(raw.lines().collect::<Vec<_>>(), lines);
    fs::write(&path, lines.join("\n") + "\n").unwrap();
    fs::remove_file(fx.store.index_meta_path()).unwrap();
    path
}

// S32
#[test]
fn a_rule_whose_revocation_cannot_be_read_is_not_shown_as_certain() {
    let fx = fixture();
    three_constraints(&fx);
    fx.say("b", "外部 API 可以用了，撤掉那条。");
    fx.retire("b", "R1", 1, "外部 API 可以用了").unwrap();
    let path = damage(&fx, "b", "revoke");
    let raw = fs::read_to_string(&path).unwrap();
    for session in ["c", "d"] {
        let note = fx.startup(session);
        assert!(note.contains("【规则记录有损坏】") && note.contains("涉及 R1：可能已被修改或撤销"), "{note}");
        assert!(note.contains("- R2 v1") && note.contains("- R3 v1"), "{note}");
    }
    // Once the line is mended the rule goes and so does the warning.
    fs::write(&path, raw.replace("[DECISION] {{", "[DECISION] {")).unwrap();
    reindex(&fx.store, Mode::Write).unwrap();
    let note = fx.startup("e");
    assert!(!note.contains("损坏") && !note.contains("- R1"), "{note}");
}

#[test]
fn an_unreadable_session_file_is_named_and_not_scanned_for_ever() {
    let fx = fixture();
    three_constraints(&fx);
    fs::write(fx.store.root.join("sessions/2026-12/坏文件.md"), [0xff, 0xfe, 0x00, 0xd8]).unwrap();
    fs::copy(fx.store.root.join(session_path(&fx, "a")), fx.store.root.join("sessions/2026-12/副本.md")).unwrap();
    assert!(fx.startup("b").contains("坏文件.md"));
    let meta = fx.store.load_index_meta().unwrap();
    assert_eq!((meta.damaged.len(), meta.rules.len(), meta.sessions.len()), (2, 3, 2));
    fx.startup("c");
    let backups = fs::read_dir(fx.store.root.join("state")).unwrap()
        .filter(|f| f.as_ref().unwrap().file_name().to_string_lossy().contains(".bad-")).count();
    assert_eq!(backups, 1, "completed once");
}

// S33
#[test]
fn the_users_later_words_win() {
    let fx = fixture();
    fx.say("a", "外部 API 随便用。");
    fx.say("a", "从现在起禁止外部 API。");
    fx.add("a", "禁止外部 API", "禁止外部 API", RuleLevel::Constraint);
    fx.say("a", "只有地图 API 除外。");
    assert!(fx.supersede("a", "R1", 1, "外部 API 随便用", "可用外部 API").unwrap_err().to_string().contains("更早"));
    fx.say("b", "再说一遍，禁止外部 API。");
    fx.repeat("b", "R1", "禁止外部 API").unwrap();
    assert!(fx.supersede("a", "R1", 1, "只有地图 API 除外", "地图 API 除外").is_err());
    assert!(fx.retire("a", "R1", 1, "只有地图 API 除外").is_err());
    assert_eq!(fx.rule("R1").unwrap().version, 1);
    fx.say("b", "地图 API 可以用。");
    assert_eq!(fx.supersede("b", "R1", 1, "地图 API 可以用", "仅地图 API").unwrap().version, 2);
}

// S34
#[test]
fn a_replacement_written_by_2_7_keeps_the_count() {
    let fx = fixture();
    three_constraints(&fx);
    fx.say("b", "说过了，禁止使用外部 API。");
    fx.repeat("b", "R1", "禁止使用外部 API").unwrap();
    fx.say("c", "测试里也禁止外部 API。");
    fx.supersede("c", "R1", 1, "测试里也禁止外部 API", "禁止外部 API，含测试").unwrap();
    let path = fx.store.root.join(session_path(&fx, "c"));
    let raw = fs::read_to_string(&path).unwrap();
    let start = raw.find(",\"repeats\":[").unwrap();
    let end = start + raw[start..].find(']').unwrap() + 1;
    fs::write(&path, format!("{}{}", &raw[..start], &raw[end..])).unwrap();
    fs::write(fx.store.root.join("state/index.stale"), "").unwrap();
    assert_eq!(fx.rule("R1").unwrap().repeats.len(), 1);
    fs::remove_file(fx.store.index_meta_path()).unwrap();
    let r1 = fx.rule("R1").unwrap();
    assert_eq!((r1.version, r1.repeats.len()), (2, 1));
}

/// Leaves the index as it is but one session short, so that it is completed.
fn add_unlisted_session(fx: &Fx) {
    let path = fx.store.root.join(session_path(fx, "a"));
    let raw = fs::read_to_string(&path).unwrap();
    let id = path.file_stem().unwrap().to_string_lossy().to_string();
    let copy: String = raw.replace(&id, "2026-12-01_000000_unlist").lines().filter(|l| !l.starts_with("- [DECISION]")).map(|l| format!("{l}\n")).collect();
    fs::write(path.with_file_name("2026-12-01_000000_unlist.md"), copy).unwrap();
}

// S35
#[test]
fn completing_an_index_does_not_revive_what_it_lists_as_retired() {
    let fx = fixture();
    three_constraints(&fx);
    fx.say("b", "外部 API 可以用了。");
    fx.retire("b", "R1", 1, "外部 API 可以用了").unwrap();
    let path = fx.store.root.join(session_path(&fx, "b"));
    let raw = fs::read_to_string(&path).unwrap();
    fs::write(&path, raw.lines().filter(|l| !l.starts_with("- [DECISION]")).map(|l| format!("{l}\n")).collect::<String>()).unwrap();
    add_unlisted_session(&fx);
    let note = fx.startup("c");
    assert!(!note.contains("- R1") && note.contains("- R2 v1"), "{note}");
}

#[test]
fn reindex_write_keeps_a_retirement_whose_decision_was_removed() {
    let fx = fixture();
    fx.say("a", "禁止使用外部 API。");
    fx.add("a", "禁止使用外部 API", "禁止外部 API", RuleLevel::Constraint);
    fx.say("b", "外部 API 可以用了。");
    fx.retire("b", "R1", 1, "外部 API 可以用了").unwrap();
    let before = fx.store.load_index_meta().unwrap();
    assert_eq!(before.retired_rules.len(), 1);
    let path = fx.store.root.join(session_path(&fx, "b"));
    let raw = fs::read_to_string(&path).unwrap();
    let without_revoke: String = raw.split_inclusive('\n')
        .filter(|line| !line.starts_with("- [DECISION] ")).collect();
    assert_ne!(raw, without_revoke);
    fs::write(path, without_revoke).unwrap();

    let report = reindex(&fx.store, Mode::Write).unwrap();
    assert_eq!(report.decisions, ["add R1"]);
    let after = fx.store.load_index_meta().unwrap();
    assert!(after.rules.is_empty());
    assert_eq!(after.retired_rules, before.retired_rules);
}

#[test]
fn sessions_with_missing_or_duplicate_ids_cannot_add_rules() {
    let fx = fixture();
    fx.say("a", "禁止使用外部 API。");
    let rule = fx.add("a", "禁止使用外部 API", "禁止外部 API", RuleLevel::Constraint);
    let source = session_path(&fx, "a");
    let raw = fs::read_to_string(fx.store.root.join(&source)).unwrap();
    let duplicate = raw.replace(r#""id":"R1""#, r#""id":"R91""#);
    assert_ne!(duplicate, raw);
    let missing_id: String = raw.replace(r#""id":"R1""#, r#""id":"R92""#)
        .split_inclusive('\n').filter(|line| !line.starts_with("- session_id: ")).collect();
    let duplicate_path = "sessions/2026-12/duplicate.md";
    let missing_id_path = "sessions/2026-12/missing-id.md";
    fs::write(fx.store.root.join(duplicate_path), duplicate).unwrap();
    fs::write(fx.store.root.join(missing_id_path), missing_id).unwrap();

    let report = reindex(&fx.store, Mode::Write).unwrap();
    assert_eq!(report.decisions, ["add R1"]);
    let meta = fx.store.load_index_meta().unwrap();
    assert_eq!(meta.rules, [rule]);
    assert_eq!(meta.sessions.len(), 1);
    assert_eq!(meta.sessions[0].raw_rel_path, source);
    assert_eq!(meta.damaged.len(), 2);
    for path in [duplicate_path, missing_id_path] {
        assert!(meta.damaged.iter().any(|d| d.whole_file && d.file == path));
    }
}

#[test]
fn a_moved_session_is_replayed_only_once_when_two_copies_exist() {
    let fx = fixture();
    fx.say("a", "禁止使用外部 API。");
    fx.add("a", "禁止使用外部 API", "禁止外部 API", RuleLevel::Constraint);
    let original = fx.store.root.join(session_path(&fx, "a"));
    let copies = ["sessions/2026-12/moved-a.md", "sessions/2026-12/moved-b.md"];
    fs::rename(&original, fx.store.root.join(copies[0])).unwrap();
    fs::copy(fx.store.root.join(copies[0]), fx.store.root.join(copies[1])).unwrap();

    let report = reindex(&fx.store, Mode::Write).unwrap();
    assert_eq!(report.decisions, ["add R1"]);
    let meta = fx.store.load_index_meta().unwrap();
    assert_eq!(meta.sessions.len(), 1);
    assert_eq!(meta.damaged.len(), 1);
    let accepted = meta.sessions[0].raw_rel_path.as_str();
    let rejected = meta.damaged[0].file.as_str();
    assert!(meta.damaged[0].whole_file);
    assert!(copies.contains(&accepted) && copies.contains(&rejected));
    assert_ne!(accepted, rejected);
}

#[test]
fn an_id_given_out_twice_keeps_the_new_rule_and_says_so() {
    let fx = fixture();
    fx.say("a", "以后禁止外部 API。");
    fx.add("a", "禁止外部 API", "禁止外部 API", RuleLevel::Constraint);
    fx.say("a", "外部 API 那条不要了。");
    fx.retire("a", "R1", 1, "外部 API 那条不要了").unwrap();
    // What 2.7.1 did on an unreadable index: start over from nothing.
    fs::write(fx.store.index_meta_path(), r#"{"rules":[],"sessions":[],"retired_rules":[]}"#).unwrap();
    let hidden = fx.store.root.join("sessions");
    let aside = fx.store.root.join("aside");
    fs::rename(&hidden, &aside).unwrap();
    fx.say("b", "提交信息用英文。");
    assert_eq!(fx.add("b", "提交信息用英文", "提交信息用英文", RuleLevel::Constraint).id, "R1");
    for month in fs::read_dir(&aside).unwrap() {
        for file in fs::read_dir(month.unwrap().path()).unwrap() {
            let file = file.unwrap();
            fs::rename(file.path(), hidden.join("2026-12").join(file.file_name())).unwrap();
        }
    }
    let note = fx.startup("c");
    assert!(note.contains("提交信息用英文") && note.contains("编号被两条规则用过"), "{note}");
    assert!(!note.contains("- R1 v1 禁止外部 API"), "{note}");
}

#[test]
fn an_index_from_2_0_keeps_its_rules() {
    let fx = fixture();
    fx.say("a", "你好。");
    let mut meta = serde_json::to_value(fx.store.load_index_meta().unwrap()).unwrap();
    meta["rules"] = serde_json::json!([{ "id": "R1", "text": "不要写死", "source_ref": "x", "updated_at": "2026-01-01" }]);
    meta.as_object_mut().unwrap().remove("retired_rules");
    fs::write(fx.store.index_meta_path(), meta.to_string()).unwrap();
    fx.startup("b");
    assert_eq!(fx.rule("R1").unwrap().text, "不要写死");
}

#[cfg(windows)]
fn hold(path: PathBuf) -> fs::File {
    use std::os::windows::fs::OpenOptionsExt;
    fs::OpenOptions::new().read(true).share_mode(3).open(path).unwrap()
}

fn assert_no_bad_backup(fx: &Fx) {
    assert!(!fs::read_dir(fx.store.root.join("state")).unwrap()
        .any(|f| f.unwrap().file_name().to_string_lossy().contains(".bad-")));
}

#[test]
#[cfg(windows)]
fn locked_index_does_not_hide_a_decision_or_reuse_its_id() {
    use tbrain_core::search::{search_memory, SearchRequest};
    let fx = fixture();
    fx.say("a", "以后离线运行，文档用中文");
    let path = fx.store.index_meta_path();
    let before = fs::read(&path).unwrap();
    let lock = hold(path.clone());
    let mut req = fx.req("a", RuleOp::Add);
    req.title = Some("离线".into());
    req.level = Some(RuleLevel::Constraint);
    req.scope = Some(RuleScope::Project);
    req.quote = Some("离线运行".into());
    let err = apply_rule_request(&fx.cfg, &req).unwrap_err().to_string();
    assert_eq!(fx.change_lines("a").len(), 1);
    let rules = tbrain_core::rules::resolve_memory_rules(&fx.cfg, "demo").unwrap();
    assert_eq!(rules.rules.len(), 1);
    assert!(err.contains("已写入") && err.contains("不要重复"), "{err}");
    let md = fs::read(fx.store.index_path()).unwrap();
    let hits = search_memory(&fx.store, &SearchRequest { query: "离线运行".into(), ..Default::default() }).unwrap();
    assert!(hits.hits[0].windows[0].rule.as_deref().unwrap().contains("R1 v1 现行"));
    assert!(!reindex(&fx.store, Mode::Check).unwrap().differences.is_empty());
    assert_eq!(fs::read(path).unwrap(), before);
    assert_eq!(fs::read(fx.store.index_path()).unwrap(), md);
    assert!(fx.store.root.join("state/index.stale").is_file());
    req.title = Some("中文".into());
    req.quote = Some("文档用中文".into());
    assert!(apply_rule_request(&fx.cfg, &req).unwrap_err().to_string().contains("已写入"));
    assert_eq!(fx.rule("R2").unwrap().text, "中文");
    drop(lock);
    assert!(fx.startup("b").contains("R1 v1"));
    assert!(!fx.store.root.join("state/index.stale").exists());
    assert_eq!(fx.add("a", "文档用中文", "中文", RuleLevel::Constraint).id, "R2");
    assert_no_bad_backup(&fx);
}

#[test]
fn marker_failure_stops_flag_before_the_decision() {
    let fx = fixture();
    fx.say("a", "离线运行");
    let path = fx.store.root.join(session_path(&fx, "a"));
    let before = fs::read(&path).unwrap();
    fs::create_dir(fx.store.root.join("state/index.stale")).unwrap();
    let mut req = fx.req("a", RuleOp::Add);
    req.title = Some("离线".into());
    req.level = Some(RuleLevel::Constraint);
    req.scope = Some(RuleScope::Project);
    req.quote = Some("离线运行".into());
    let err = apply_rule_request(&fx.cfg, &req).unwrap_err().to_string();
    assert!(err.contains("未写入"), "{err}");
    assert_eq!(fs::read(path).unwrap(), before);
}

#[test]
fn missing_session_cannot_receive_a_reused_decision() {
    let fx = fixture();
    fx.say("a", "禁止外部 API");
    fx.add("a", "禁止外部 API", "禁用 API", RuleLevel::Constraint);
    fx.say("b", "核对标题");
    fs::remove_file(fx.store.root.join(session_path(&fx, "b"))).unwrap();
    let mut req = fx.req("b", RuleOp::Supersede);
    req.reuse_evidence = true;
    req.target = Some("R1".into());
    req.base_version = Some(1);
    req.title = Some("禁止外部 API".into());
    assert!(apply_rule_request(&fx.cfg, &req).unwrap_err().to_string().contains("未写入"));
    assert!(!fx.store.root.join("decisions.md").exists());
    assert_eq!(fx.rule("R1").unwrap().version, 1);
}

#[test]
fn a_session_file_moved_or_deleted_by_hand_does_not_lose_later_words() {
    let fx = fixture();
    fx.say("a", "第一句");
    let old = fx.store.root.join(session_path(&fx, "a"));
    let moved = fx.store.root.join("sessions/2020-01").join(old.file_name().unwrap());
    fs::create_dir_all(moved.parent().unwrap()).unwrap();
    fs::rename(&old, &moved).unwrap();
    fx.say("a", "第二句");
    let words = |path: &PathBuf| -> Vec<String> {
        read_and_parse_session(path).unwrap().blocks.into_iter().map(|b| b.content).collect()
    };
    assert_eq!(words(&moved), ["第一句", "第二句"]);
    fs::remove_file(&moved).unwrap();
    fx.say("a", "第三句");
    assert_eq!(words(&fx.store.root.join(session_path(&fx, "a"))), ["第三句"]);
}

#[test]
fn search_and_evidence_survive_a_session_file_moved_or_deleted_in_an_editor() {
    use tbrain_core::search::{search_memory, SearchRequest};
    let fx = fixture();
    three_constraints(&fx);
    fx.say("b", "另一场也提到外部 API");
    let hits = || search_memory(&fx.store, &SearchRequest { query: "外部 API".into(), ..Default::default() }).unwrap().hits.len();
    assert_eq!(hits(), 2);
    let before = fx.startup("c");
    let old = fx.store.root.join(session_path(&fx, "a"));
    let moved = fx.store.root.join("sessions/归档").join(old.file_name().unwrap());
    fs::create_dir_all(moved.parent().unwrap()).unwrap();
    fs::rename(&old, &moved).unwrap();
    assert_eq!(hits(), 2);
    let rules = |note: &str| note.lines().filter(|l| l.starts_with("- R") || l.contains("原话：")).map(str::to_string).collect::<Vec<_>>();
    assert_eq!(rules(&fx.startup("d")), rules(&before), "the user's words are found in the new folder");
    fs::remove_file(&moved).unwrap();
    assert_eq!(hits(), 1);
    let note = fx.startup("e");
    assert!(note.contains("- R1 v1") && note.contains("只剩这一段") && !note.contains("原话无法读取"), "{note}");
    assert!(reindex(&fx.store, Mode::Check).unwrap().differences.is_empty());
}

#[test]
#[cfg(windows)]
fn an_index_that_cannot_be_read_does_not_look_like_withdrawn_rules() {
    use std::os::windows::fs::OpenOptionsExt;
    let mut fx = fixture();
    fx.cfg.role_policy.ignore_subprocesses = false;
    let mut meta = fx.store.load_index_meta().unwrap();
    meta.rules.push(LongTermRule { id: "R8".into(), text: "离线".into(), source_ref: "old#U1".into(), ..Default::default() });
    fx.store.write_index_and_meta(&meta).unwrap();
    let hook = |event, text| {
        let payload = serde_json::json!({"cwd": fx.cfg.projects[0].paths[0], "session_id": "a", "prompt": text});
        tbrain_core::hook::handle_hook(&fx.cfg, "codex", event, &payload).unwrap().to_string()
    };
    assert!(hook("session_start", "").contains("R8"));
    let lock = fs::OpenOptions::new().read(true).share_mode(0).open(fx.store.index_meta_path()).unwrap();
    assert_eq!(hook("user_prompt", "第一句"), "{}");
    drop(lock);
    assert_eq!(hook("user_prompt", "第二句"), "{}");
}

#[test]
fn replay_preserves_a_repeated_legacy_rule_without_add() {
    let fx = fixture();
    fx.say("a", "离线运行");
    let mut meta = fx.store.load_index_meta().unwrap();
    meta.rules.push(LongTermRule { id: "R8".into(), text: "离线".into(), source_ref: "old#U1".into(), ..Default::default() });
    fx.store.write_index_and_meta(&meta).unwrap();
    fx.repeat("a", "R8", "离线运行").unwrap();
    fs::write(fx.store.root.join("state/index.stale"), "").unwrap();
    reindex(&fx.store, Mode::Write).unwrap();
    assert_eq!(fx.rule("R8").unwrap().repeats.len(), 1);
    assert!(!fx.store.root.join("state/index.stale").exists());
    assert_no_bad_backup(&fx);
}

#[test]
#[cfg(windows)]
fn prompts_survive_locked_indexes_and_repair_the_title() {
    use std::os::windows::fs::OpenOptionsExt;
    for mode in ["meta", "markdown", "exclusive"] {
        let mut fx = fixture();
        fx.cfg.role_policy.ignore_subprocesses = false;
        fx.store.ensure_initialized().unwrap();
        let lock = match mode {
            "markdown" => hold(fx.store.index_path()),
            "exclusive" => fs::OpenOptions::new().read(true).share_mode(0).open(fx.store.index_meta_path()).unwrap(),
            _ => hold(fx.store.index_meta_path()),
        };
        let prompt = |text| {
            let payload = serde_json::json!({"cwd": fx.cfg.projects[0].paths[0], "session_id": "a", "prompt": text});
            tbrain_core::hook::handle_hook(&fx.cfg, "codex", "user_prompt", &payload).unwrap();
        };
        prompt("第一句");
        prompt("第二句");
        drop(lock);
        prompt("第三句");
        let stored: tbrain_core::storage::IndexMeta = serde_json::from_slice(&fs::read(fx.store.index_meta_path()).unwrap()).unwrap();
        assert_eq!(stored.sessions.len(), 1);
        assert_eq!(stored.sessions[0].title, "第一句");
        assert!(fs::read_to_string(fx.store.index_path()).unwrap().contains("第一句"));
        let path = fx.store.root.join(session_path(&fx, "a"));
        assert_eq!(fs::read_dir(path.parent().unwrap()).unwrap().count(), 1);
        let blocks = read_and_parse_session(&path).unwrap().blocks;
        assert_eq!(blocks.iter().map(|b| (&*b.block_id, &*b.content)).collect::<Vec<_>>(),
            [("U1", "第一句"), ("U2", "第二句"), ("U3", "第三句")]);
        let _session_lock = hold(path);
        assert!(fx.store.append_message("codex", "a", "user", "第四句", Utc::now()).is_err());
        assert_no_bad_backup(&fx);
    }
}
