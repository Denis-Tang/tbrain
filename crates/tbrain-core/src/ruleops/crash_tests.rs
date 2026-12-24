use super::*;
use crate::{config::fault, reindex::session_files};
use std::collections::{BTreeMap, BTreeSet};

#[test]
fn randomized_writes_survive_restart() {
    let runs = std::env::var("TBRAIN_CRASH_RUNS").ok().and_then(|s| s.parse().ok()).unwrap_or(24);
    for seed in 1..=runs {
        let mut trace = Vec::new();
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| sequence(seed, &mut trace)));
        if let Err(err) = result {
            eprintln!("种子 {seed}，操作序列\n{}", trace.join("\n"));
            std::panic::resume_unwind(err);
        }
    }
}

fn sequence(seed: u64, trace: &mut Vec<String>) {
    let mut x = seed;
    let mut pick = |n| {
        x = x.wrapping_mul(6364136223846793005).wrapping_add(1);
        (x >> 32) as usize % n
    };
    let tmp = tempfile::tempdir().unwrap();
    let mut cfg = TbrainConfig { memory_root: tmp.path().into(), ..Default::default() };
    cfg.upsert_project("demo".into(), vec![]);
    let restart = || ProjectStore::new(tmp.path(), "demo", "demo");
    let mut rules = BTreeMap::<String, (u32, String, usize)>::new();
    let mut messages = BTreeMap::<String, Vec<String>>::new();
    let mut added = BTreeSet::new();
    let mut decisions = 0;
    let mut session = "0".to_string();
    let mut evidence = None;
    for step in 1..=32 {
        let store = restart();
        let at = chrono::DateTime::from_timestamp(1_800_000_000 + step, 0).unwrap();
        let fail = pick(9);
        let choice = pick(7);
        fault::fail_after(Some(fail));
        if choice == 0 {
            session = step.to_string();
            evidence = None;
            trace.push(format!("新会话 {session}，成功 {fail} 次后中断"));
            let open = |s: &ProjectStore| s.get_or_create_session("pi", &session, at);
            if open(&store).is_err() {
                fault::fail_after(None);
                open(&restart()).unwrap();
            }
            messages.entry(session.clone()).or_default();
        } else if choice <= 2 || evidence.is_none() {
            let msg = format!("第 {step} 句");
            trace.push(format!("{session} {msg}，成功 {fail} 次后中断"));
            let say = |s: &ProjectStore| s.append_message("pi", &session, "user", &msg, at);
            if say(&store).is_err() {
                fault::fail_after(None);
                assert!(say(&restart()).unwrap().is_some());
            }
            messages.entry(session.clone()).or_default().push(msg.clone());
            evidence = Some(msg);
        } else {
            let op = match choice {
                _ if rules.is_empty() => RuleOp::Add,
                4 => RuleOp::Supersede,
                5 => RuleOp::Retire,
                6 => RuleOp::Repeat,
                _ => RuleOp::Add,
            };
            let add = op == RuleOp::Add;
            let id = if add {
                format!("R{}", added.len() + 1)
            } else {
                rules.keys().nth(pick(rules.len())).unwrap().clone()
            };
            let title = format!("标题 {step}");
            let req = RuleRequest {
                project_id: "demo".into(),
                host_key: format!("pi:{session}"),
                op,
                quote: evidence.take(),
                block: None,
                reuse_evidence: false,
                cwd: None,
                level: add.then_some(RuleLevel::Constraint),
                scope: add.then_some(RuleScope::Project),
                title: matches!(op, RuleOp::Add | RuleOp::Supersede).then_some(title.clone()),
                target: (!add).then_some(id.clone()),
                base_version: rules.get(&id).map(|r| r.0),
            };
            trace.push(format!("{session} {op:?} {id} {step}，成功 {fail} 次后中断"));
            let committed = match apply_rule_request(&cfg, &req) {
                Ok(out) => {
                    assert_eq!(out.rule.id, id);
                    true
                }
                Err(err) => {
                    let msg = err.to_string();
                    assert!(msg.contains("已写入") || msg.contains("未写入"), "{err:#}");
                    msg.contains("已写入")
                }
            };
            if committed {
                decisions += 1;
                match op {
                    RuleOp::Add => {
                        assert!(added.insert(id.clone()));
                        rules.insert(id, (1, title, 0));
                    }
                    RuleOp::Supersede => {
                        let old = rules.get_mut(&id).unwrap();
                        old.0 += 1;
                        old.1 = title;
                    }
                    RuleOp::Retire => {
                        rules.remove(&id).unwrap();
                    }
                    RuleOp::Repeat => rules.get_mut(&id).unwrap().2 += 1,
                }
            }
        }
        fault::fail_after(None);
        let store = restart();
        let meta = store.load_index_meta().unwrap();
        assert_eq!(meta.rules.len(), rules.len());
        let current: BTreeMap<_, _> =
            meta.rules.into_iter().map(|r| (r.id, (r.version, r.text, r.repeats.len()))).collect();
        assert_eq!(current, rules);
        let mut actual = BTreeMap::new();
        let mut ids = BTreeSet::new();
        let mut count = 0;
        for file in session_files(&store, false).unwrap() {
            let s = read_and_parse_session(&file).unwrap();
            let mut words = Vec::new();
            for b in s.blocks {
                words.push(b.content);
                assert_eq!(b.block_id, format!("U{}", words.len()));
            }
            assert!(actual.insert(s.host_session_id, words).is_none());
            for line in s.change_lines {
                let d: serde_json::Value = serde_json::from_str(line.strip_prefix("- [DECISION] ").unwrap()).unwrap();
                count += 1;
                if d["action"] == "add" {
                    assert!(ids.insert(d["rule"]["id"].as_str().unwrap().to_string()));
                }
            }
        }
        assert_eq!(actual, messages);
        assert_eq!(ids, added);
        assert_eq!(count, decisions);
    }
}
