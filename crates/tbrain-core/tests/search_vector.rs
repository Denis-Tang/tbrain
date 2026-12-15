//! docs/VECTOR.md: the vector fallback joins only when keywords have little to go on.
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};
use tbrain_core::search::{search_memory, SearchRequest, SearchResult};
use tbrain_core::storage::{parse_flexible_timestamp, ProjectStore};
use tbrain_core::vector::{Embed, EmbedderRef};

/// Caches go under TBRAIN_HOME; point every test in this binary at one private directory.
fn isolated_home() {
    static HOME: OnceLock<tempfile::TempDir> = OnceLock::new();
    let dir = HOME.get_or_init(|| tempfile::tempdir().unwrap());
    std::env::set_var("TBRAIN_HOME", dir.path());
}

/// Bilingual concept counts: 登录 and login land on the same axis.
struct Concepts {
    calls: AtomicUsize,
    texts: AtomicUsize,
    fail: bool,
}

const AXES: &[&[&str]] = &[
    &["login", "登录", "sign-in"],
    &["timeout", "超时", "timed out"],
    &["deploy", "部署", "release"],
    &["cat", "猫", "kitten"],
];

impl Embed for Concepts {
    fn embed(&self, texts: &[String]) -> anyhow::Result<Vec<Vec<f32>>> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.texts.fetch_add(texts.len(), Ordering::SeqCst);
        if self.fail {
            anyhow::bail!("model crashed");
        }
        Ok(texts
            .iter()
            .map(|t| {
                let t = t.to_lowercase();
                let mut v: Vec<f32> = AXES.iter().map(|words| words.iter().map(|w| t.matches(w).count() as f32).sum()).collect();
                v.push(0.1);
                let n = v.iter().map(|x| x * x).sum::<f32>().sqrt();
                v.iter().map(|x| x / n).collect()
            })
            .collect())
    }
    fn model(&self) -> &str {
        "concepts-test"
    }
}

fn embedder(fail: bool) -> (Arc<Concepts>, EmbedderRef) {
    let e = Arc::new(Concepts { calls: AtomicUsize::new(0), texts: AtomicUsize::new(0), fail });
    (e.clone(), EmbedderRef(e))
}

fn store_with(name: &str, sessions: &[(&str, &str)]) -> (tempfile::TempDir, ProjectStore) {
    isolated_home();
    let tmp = tempfile::tempdir().unwrap();
    let store = ProjectStore::new(tmp.path(), name, name);
    for (i, (key, text)) in sessions.iter().enumerate() {
        let at = parse_flexible_timestamp(&format!("2023-03-{:02}T09:00:00Z", i + 1)).unwrap();
        store.append_message("pi", key, "user", text, at).unwrap();
    }
    (tmp, store)
}

fn search(store: &ProjectStore, query: &str, e: Option<EmbedderRef>, vector: &str) -> SearchResult {
    search_memory(store, &SearchRequest { query: query.into(), embedder: e, vector: vector.into(), ..Default::default() }).unwrap()
}

fn lines(r: &SearchResult) -> Vec<String> {
    r.hits.iter().map(|h| h.windows[0].excerpt.lines().next().unwrap_or_default().to_string()).collect()
}

fn english_memory(name: &str) -> (tempfile::TempDir, ProjectStore) {
    store_with(name, &[
        ("a", "The login page timed out after the proxy change."),
        ("b", "We adopted a kitten named Miso."),
        ("c", "Release notes for the deploy script."),
        ("d", "Lunch plans for Friday."),
    ])
}

#[test]
fn a_chinese_query_over_english_memory_is_found_by_meaning() {
    let (_tmp, store) = english_memory("cross");
    let (calls, e) = embedder(false);
    let r = search(&store, "登录 超时", Some(e.clone()), "auto");
    let v = r.vector.as_ref().expect("fallback considered");
    assert_eq!((v.reason.as_str(), v.used), ("cross_language", true));
    assert!(lines(&r)[0].contains("login page timed out"), "{:?}", lines(&r));
    assert!(r.hits[0].by_meaning);
    assert!(v.added_sessions >= 1);

    // The second search reuses the cache (messages and this query): nothing is embedded.
    let before = calls.calls.load(Ordering::SeqCst);
    let r2 = search(&store, "登录 超时", Some(e), "auto");
    assert_eq!(lines(&r2), lines(&r));
    assert_eq!(calls.calls.load(Ordering::SeqCst), before);
}

#[test]
fn few_keyword_hits_are_topped_up_by_meaning() {
    let (_tmp, store) = store_with("few", &[
        ("a", "Deploy checklist for staging."),
        ("b", "The release went out on Friday."),
        ("c", "Lunch plans."),
        ("d", "Login page notes."),
    ]);
    let (_, e) = embedder(false);
    // One session says "deploy"; the one that says "release" means the same and joins it.
    let r = search(&store, "deploy", Some(e), "auto");
    let v = r.vector.as_ref().unwrap();
    assert_eq!((v.reason.as_str(), v.used), ("few_hits", true));
    let l = lines(&r);
    assert!(l[0].contains("Deploy checklist") && !r.hits[0].by_meaning, "{l:?}");
    assert!(l[1].contains("release went out") && r.hits[1].by_meaning, "{l:?}");
}

#[test]
fn enough_keyword_hits_leave_vectors_out() {
    let (_tmp, store) = store_with("plenty", &[
        ("a", "login form"), ("b", "login timeout"), ("c", "login page"), ("d", "deploy"),
    ]);
    let (calls, e) = embedder(false);
    let r = search(&store, "login", Some(e), "auto");
    assert!(r.vector.is_none());
    assert_eq!(calls.calls.load(Ordering::SeqCst), 0);
}

#[test]
fn chinese_words_the_memory_already_has_do_not_trigger() {
    // Mixed memory: 登录 is known, 超时 is not. Only a query whose Chinese is entirely unknown
    // triggers, the case measured in bench/README.md.
    let (_tmp, store) = store_with("mixed", &[
        ("a", "登录页面改好了"), ("b", "登录按钮"), ("c", "登录日志"), ("d", "timeout settings"),
    ]);
    let (calls, e) = embedder(false);
    let r = search(&store, "登录 超时", Some(e), "auto");
    assert!(r.vector.is_none(), "{:?}", r.vector);
    assert_eq!(calls.calls.load(Ordering::SeqCst), 0);
}

#[test]
fn off_and_strict_mode_never_use_vectors() {
    let (_tmp, store) = english_memory("off");
    let (calls, e) = embedder(false);
    assert!(search(&store, "登录 超时", Some(e.clone()), "off").vector.is_none());
    let strict = search_memory(&store, &SearchRequest {
        query: "登录 超时".into(), mode: "all".into(), embedder: Some(e), ..Default::default()
    }).unwrap();
    assert!(strict.vector.is_none());
    assert_eq!(calls.calls.load(Ordering::SeqCst), 0);
}

#[test]
fn a_failing_model_leaves_the_keyword_result_alone() {
    let (_tmp, store) = english_memory("fail");
    let (_, e) = embedder(true);
    let with = search(&store, "deploy kitten", Some(e), "auto");
    let without = search(&store, "deploy kitten", None, "off");
    let v = with.vector.as_ref().unwrap();
    assert!(!v.used && v.note.as_deref().unwrap().contains("model crashed"));
    assert_eq!(lines(&with), lines(&without));
}
