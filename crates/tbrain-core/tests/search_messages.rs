//! docs/SEARCH.md, cases Q01-Q13.
use std::collections::HashSet;
use tbrain_core::search::{render_text, search_memory, SearchRequest, SearchResult, SearchWindow, SEARCH_JSON_BUDGET};
use tbrain_core::storage::{parse_flexible_timestamp, LongTermRule, ProjectStore, RetiredRule};

/// Messages as (session, day of March 2026, role, text).
fn store_with(messages: &[(&str, u32, &str, &str)]) -> (tempfile::TempDir, ProjectStore) {
    let tmp = tempfile::tempdir().unwrap();
    let store = ProjectStore::new(tmp.path(), "q", "Q");
    for (session, day, role, text) in messages {
        let at = parse_flexible_timestamp(&format!("2026-03-{day:02}T09:00:00Z")).unwrap();
        store.append_message("pi", session, role, text, at).unwrap();
    }
    (tmp, store)
}

fn search(store: &ProjectStore, request: SearchRequest) -> SearchResult {
    let result = search_memory(store, &SearchRequest { vector: "off".into(), ..request }).unwrap();
    // Q10 holds for every search in this file.
    let bytes = serde_json::to_vec(&result).unwrap().len();
    assert!(bytes <= SEARCH_JSON_BUDGET, "{bytes} bytes");
    result
}

fn ask(store: &ProjectStore, query: &str) -> SearchResult {
    search(store, SearchRequest { query: query.into(), ..Default::default() })
}

fn windows(result: &SearchResult) -> Vec<&SearchWindow> {
    result.hits.iter().flat_map(|h| &h.windows).collect()
}

#[test]
fn q01_one_sentence_of_the_user_beats_a_long_reply() {
    let long = "库存同步的方案：库存同步先查库存，再写库存。\n".repeat(40);
    let (_tmp, store) = store_with(&[
        ("a", 1, "user", "看一下这个需求"),
        ("a", 1, "assistant", &long),
        ("b", 2, "user", "库存不要用定时任务同步"),
    ]);
    let r = ask(&store, "库存 同步");
    let first = windows(&r)[0];
    assert_eq!((first.role.as_str(), first.excerpt.as_str()), ("user", "库存不要用定时任务同步"));
    assert_eq!((r.user_messages.matched, r.assistant_messages.matched), (1, 1));
}

#[test]
fn q02_pages_show_every_matching_message_exactly_once() {
    let text = |i: usize| format!("第 {i} 次说库存：{}", "先核对数量再改。".repeat(100));
    let texts: Vec<String> = (0..12).map(text).collect();
    let mut messages: Vec<_> = texts.iter().take(8).map(|t| ("a", 1, "user", t.as_str())).collect();
    messages.extend(texts[8..].iter().map(|t| ("b", 2, "assistant", t.as_str())));
    let (_tmp, store) = store_with(&messages);
    let (mut seen, mut page) = (Vec::new(), 1);
    loop {
        let r = search(&store, SearchRequest { query: "库存".into(), page, ..Default::default() });
        for hit in &r.hits {
            seen.extend(hit.windows.iter().map(|w| (hit.session_id.clone(), w.block_id.clone())));
        }
        assert_eq!(r.user_messages.matched + r.assistant_messages.matched, 12);
        assert_eq!(r.user_messages.shown + r.assistant_messages.shown, seen.len());
        if !r.has_more {
            assert!(!r.coverage_summary.contains("--page"), "{}", r.coverage_summary);
            break;
        }
        assert!(r.coverage_summary.contains(&format!("--page {}", page + 1)), "{}", r.coverage_summary);
        page += 1;
    }
    assert!(page > 1);
    assert_eq!((seen.len(), seen.iter().collect::<HashSet<_>>().len()), (12, 12));
}

#[test]
fn q03_a_word_only_the_assistant_used_is_on_the_first_page() {
    let said: Vec<String> = (0..30).map(|i| format!("部署第 {i} 步：{}", "部署前先备份。".repeat(80))).collect();
    let mut messages: Vec<_> = said.iter().map(|t| ("a", 1, "user", t.as_str())).collect();
    messages.push(("b", 2, "assistant", "配置写在 deploy_plan.toml 里。"));
    let (_tmp, store) = store_with(&messages);
    let r = ask(&store, "部署 deploy_plan.toml");
    let shown = windows(&r);
    assert!(shown.iter().any(|w| w.role == "user"));
    assert!(shown.iter().any(|w| w.role == "assistant" && w.excerpt.contains("deploy_plan.toml")));
}

#[test]
fn q04_role_user_means_the_users_own_words() {
    let (_tmp, store) = store_with(&[
        ("a", 1, "user", "帮我改一下"),
        ("a", 1, "assistant", "已改 Zephyr 的配置"),
    ]);
    let mut meta = store.load_index_meta().unwrap();
    meta.sessions[0].title = "Zephyr 配置".into();
    store.write_index_and_meta(&meta).unwrap();
    let r = search(&store, SearchRequest { query: "Zephyr".into(), role: "user".into(), ..Default::default() });
    assert!(r.hits.is_empty() && !r.has_more);
    assert_eq!(r.total_matching_sessions, 0);
}

#[test]
fn q05_two_characters_apart_are_not_a_word() {
    let (_tmp, store) = store_with(&[("a", 1, "user", "库房还有位置，存在哪都行")]);
    assert!(ask(&store, "库存").hits.is_empty());
}

#[test]
fn q06_a_rule_title_leads_to_the_words_behind_it() {
    let (_tmp, store) = store_with(&[
        ("a", 1, "user", "以后不要调第三方的东西"),
        ("a", 1, "assistant", "我会使用离线方案"),
        ("b", 2, "user", "把按钮改成蓝色"),
    ]);
    let mut meta = store.load_index_meta().unwrap();
    let path = meta.sessions.iter().find(|s| s.title.contains("第三方")).unwrap().raw_rel_path.clone();
    meta.rules.push(LongTermRule {
        id: "R1".into(),
        text: "禁止外部接口".into(),
        source_ref: format!("{path}#U1"),
        quote: Some("不要调第三方的东西".into()),
        ..Default::default()
    });
    store.write_index_and_meta(&meta).unwrap();
    let r = ask(&store, "外部接口");
    let w = windows(&r)[0];
    assert_eq!(w.excerpt, "以后不要调第三方的东西");
    assert!(w.rule.as_deref().unwrap().contains("R1 v1 现行"), "{:?}", w.rule);
    assert!(render_text(&r).contains("[规则 R1 v1 现行：禁止外部接口]"));

    let rule = meta.rules.pop().unwrap();
    meta.retired_rules.push(RetiredRule {
        id: rule.id,
        text: rule.text,
        source_ref: rule.source_ref,
        retired_at: "2026-03-05T00:00:00Z".into(),
        ..Default::default()
    });
    store.write_index_and_meta(&meta).unwrap();
    assert!(ask(&store, "外部接口").hits.is_empty());
    let label = windows(&ask(&store, "第三方"))[0].rule.clone().unwrap();
    assert!(label.contains("已撤销") && label.contains("不是现行要求"), "{label}");

    // An assistant-only match must not bring the retired instruction back as unmarked context.
    let r = ask(&store, "离线方案");
    let w = windows(&r)[0];
    assert_eq!(w.role, "assistant");
    assert!(w.rule.is_none());
    assert_eq!(serde_json::to_value(w).unwrap()["context"]["rule"], label);
    assert!(render_text(&r).contains(&format!("前一条 [USER] U1 [{label}]：以后不要调第三方的东西")));
}

#[test]
fn q07_a_long_message_is_cut_around_the_match() {
    let long = format!("{}\n最后一点：端口固定用 9443。", "先说背景，再说目标，然后说现状。\n".repeat(180));
    let keys: Vec<String> = (0..12).map(|i| format!("s{i}")).collect();
    let messages: Vec<_> = keys.iter().enumerate().map(|(i, k)| (k.as_str(), i as u32 + 1, "user", long.as_str())).collect();
    let (_tmp, store) = store_with(&messages);
    let r = ask(&store, "9443");
    assert_eq!(r.hits.len(), 12);
    for w in windows(&r) {
        assert!(w.truncated && w.excerpt.contains("9443"), "{}", w.excerpt);
        assert!(long.contains(&w.excerpt), "the excerpt is consecutive original text");
    }
    assert!(render_text(&r).contains("--around-block U1"));
}

#[test]
fn q08_a_short_answer_comes_with_the_question() {
    let (_tmp, store) = store_with(&[
        ("a", 1, "user", "先把测试跑完"),
        ("a", 1, "assistant", &format!("{}全部通过。要推送到远端吗？", "测试结果如下。".repeat(60))),
        ("a", 1, "user", "推送吧"),
        ("a", 1, "assistant", "推送完成"),
    ]);
    let r = ask(&store, "推送");
    let shown = windows(&r);
    let answer = shown.iter().find(|w| w.block_id == "U2").unwrap();
    assert_eq!(answer.excerpt, "推送吧");
    let context = answer.context.as_ref().unwrap();
    assert_eq!((context.role.as_str(), context.block_id.as_str()), ("assistant", "A1"));
    assert!(context.text.ends_with("要推送到远端吗？"));
    let reply = shown.iter().find(|w| w.block_id == "A2").unwrap();
    assert_eq!(reply.context.as_ref().unwrap().text, "推送吧");
}

#[test]
fn q09_the_newest_word_on_the_subject_is_on_the_first_page() {
    let old = "库存同步方案：库存同步每天跑一次，库存同步失败就重试";
    let keys: Vec<String> = (0..12).map(|i| format!("s{i}")).collect();
    let mut messages: Vec<_> = keys.iter().enumerate().map(|(i, k)| (k.as_str(), i as u32 + 1, "user", old)).collect();
    let newest = format!("{}库存同步改成每小时", "另外几件事也说一下，页面颜色先不动，按钮也先不动。".repeat(8));
    messages.push(("new", 20, "user", &newest));
    let (_tmp, store) = store_with(&messages);
    let r = ask(&store, "库存同步");
    assert_eq!((r.hits.len(), r.total_matching_sessions), (12, 13));
    assert!(windows(&r).iter().any(|w| w.excerpt.contains("改成每小时")));
}

#[test]
fn q10_the_page_stays_inside_its_budget() {
    let text = "库存 \"quoted\" \\path\\ 同步\n".repeat(120);
    let keys: Vec<String> = (0..40).map(|i| format!("s{i}")).collect();
    let messages: Vec<_> = keys.iter().enumerate()
        .flat_map(|(i, k)| ["user", "assistant"].map(|role| (k.as_str(), i as u32 % 28 + 1, role, text.as_str())))
        .collect();
    let (_tmp, store) = store_with(&messages);
    for limit in [1, 12, 50] {
        for page in [1, 2, 5] {
            // `search` checks the size.
            search(&store, SearchRequest { query: "库存 quoted 同步 昨天".into(), limit, page, ..Default::default() });
        }
    }
}

#[test]
fn q11_an_emptied_message_behind_a_rule_does_not_break_searching() {
    let (_tmp, store) = store_with(&[("a", 1, "user", "不要调第三方的东西"), ("b", 2, "user", "外部接口先放着")]);
    let path = store.load_index_meta().unwrap().sessions.iter().find(|s| s.date.ends_with("01")).unwrap().raw_rel_path.clone();
    let mut meta = store.load_index_meta().unwrap();
    meta.rules.push(LongTermRule { id: "R1".into(), text: "禁止外部接口".into(), source_ref: format!("{path}#U1"), version: 1, ..Default::default() });
    store.write_index_and_meta(&meta).unwrap();
    let file = store.root.join(&path);
    std::fs::write(&file, std::fs::read_to_string(&file).unwrap().replace("不要调第三方的东西", "")).unwrap();
    assert_eq!(windows(&ask(&store, "外部接口"))[0].excerpt, "外部接口先放着");
}

#[test]
fn q12_a_word_is_found_wherever_a_long_message_is_cut() {
    for before in 1195..1205 {
        let text = format!("{}库存{}", "好".repeat(before), "的".repeat(100));
        let (_tmp, store) = store_with(&[("a", 1, "user", &text)]);
        let r = ask(&store, "库存");
        assert_eq!(r.user_messages.matched, 1, "{before}");
        assert!(windows(&r)[0].excerpt.contains("库存"), "{before}");
    }
}

#[test]
fn q13_preview_titles_do_not_crowd_out_the_users_last_sentence() {
    let keys: Vec<_> = (1..=24).map(|i| format!("s{i}")).collect();
    let text = format!("库存同步：{}最终改为每小时。", "背景".repeat(105));
    let messages: Vec<_> = keys.iter().enumerate()
        .map(|(i, k)| (k.as_str(), i as u32 + 1, "user", text.as_str())).collect();
    let (_tmp, store) = store_with(&messages);
    let r = ask(&store, "库存同步");
    assert_eq!(r.hits.len(), 12);
    assert!(r.has_more && !r.unexpanded_sessions.is_empty());
    assert!(windows(&r).iter().all(|w| w.excerpt == text), "{:?}", windows(&r)[0]);
}
