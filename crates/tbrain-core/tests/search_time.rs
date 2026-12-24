//! docs/TIMELINE.md "搜索怎样用": time words in the query, resolved dates in the results.
use chrono::{DateTime, FixedOffset, Utc};
use tbrain_core::temporal::Zone;
use tbrain_core::search::{search_memory, SearchRequest, SearchResult};
use tbrain_core::storage::{parse_flexible_timestamp, ProjectStore};

fn store_with(sessions: &[(&str, &str, &str)]) -> (tempfile::TempDir, ProjectStore) {
    let tmp = tempfile::tempdir().unwrap();
    let store = ProjectStore::new(tmp.path(), "t", "T");
    for (key, at, text) in sessions {
        store.append_message("pi", key, "user", text, parse_flexible_timestamp(at).unwrap()).unwrap();
    }
    (tmp, store)
}

fn clock(now: &str, offset_hours: i32) -> Option<(DateTime<Utc>, Zone)> {
    Some((parse_flexible_timestamp(now).unwrap(), Zone::Fixed(FixedOffset::east_opt(offset_hours * 3600).unwrap())))
}

fn search(store: &ProjectStore, query: &str, now: &str, time: &str, limit: usize) -> SearchResult {
    search_memory(store, &SearchRequest {
        query: query.into(),
        time: time.into(),
        limit,
        clock: clock(now, 0),
        ..Default::default()
    })
    .unwrap()
}

fn first_lines(result: &SearchResult) -> Vec<String> {
    result.hits.iter().map(|h| h.windows[0].excerpt.lines().next().unwrap_or_default().to_string()).collect()
}

fn fixture() -> (tempfile::TempDir, ProjectStore) {
    store_with(&[
        ("old", "2023-01-10T10:00:00Z", "I adopted a cat named Miso."),
        ("target", "2023-03-01T02:43:00Z", "I just signed a contract with my first client today."),
        ("noise", "2023-03-20T09:00:00Z", "Planning my business milestone strategy for the year."),
        ("mass", "2023-03-26T01:51:00Z", "I just got back from Sunday mass at St. Mary's Church on March 19th."),
    ])
}

#[test]
fn a_session_from_that_time_is_listed_even_without_the_keywords() {
    let (_tmp, store) = fixture();
    let r = search(&store, "What business milestone did I mention four weeks ago?", "2023-03-28T20:35:00Z", "auto", 8);
    let lines = first_lines(&r);
    // The exact keyword hit outside the window still leads; the in-window session follows it.
    assert!(lines[0].contains("business milestone"), "{lines:?}");
    assert!(lines[1].contains("first client"), "{lines:?}");
    let tw = r.time_window.as_ref().expect("time window reported");
    assert_eq!(tw.today, "2023-03-28");
    assert_eq!(tw.mentions[0].text, "four weeks ago");
    assert_eq!(tw.mentions[0].date, "2023-02-25..2023-03-03");
    assert_eq!(tw.searched, vec!["2023-02-22..2023-03-06".to_string()]);
    assert_eq!((tw.sessions_in_window, tw.listed_by_time_only), (0, 1));
}

#[test]
fn time_off_is_plain_keyword_search() {
    let (_tmp, store) = fixture();
    let r = search(&store, "What business milestone did I mention four weeks ago?", "2023-03-28T20:35:00Z", "off", 8);
    assert!(r.time_window.is_none());
    assert!(!first_lines(&r).iter().any(|l| l.contains("first client")));
}

#[test]
fn windows_carry_dates_resolved_against_the_message() {
    let (_tmp, store) = fixture();
    let r = search(&store, "Sunday mass St. Mary's", "2023-03-28T20:35:00Z", "auto", 8);
    assert!(r.time_window.is_none(), "no time words in the query");
    let w = &r.hits[0].windows[0];
    let note = w.dates.iter().find(|d| d.text == "March 19th").expect("resolved date");
    assert_eq!((note.date.as_str(), note.days_ago), ("2023-03-19", Some(9)));
    assert_eq!(r.hits[0].windows[0].days_ago, Some(2));
}

#[test]
fn local_dates_follow_the_zone() {
    // 20:00 UTC on March 1st is already March 2nd in UTC+8, so "yesterday" is March 1st.
    let (_tmp, store) = store_with(&[("late", "2023-03-01T20:00:00Z", "My laptop died yesterday.")]);
    let r = search_memory(&store, &SearchRequest {
        query: "laptop".into(),
        clock: clock("2023-03-03T01:00:00Z", 8),
        ..Default::default()
    })
    .unwrap();
    let note = &r.hits[0].windows[0].dates[0];
    assert_eq!((note.date.as_str(), note.days_ago), ("2023-03-01", Some(2)));
    assert_eq!(r.hits[0].windows[0].days_ago, Some(1));
}

#[test]
fn a_wide_window_does_not_bury_keyword_hits() {
    let (_tmp, store) = fixture();
    let r = search(&store, "cat in 2023", "2023-12-31T12:00:00Z", "auto", 2);
    let tw = r.time_window.as_ref().unwrap();
    assert_eq!(tw.listed_by_time_only, 0, "three keyword-less sessions do not fit a page of two");
    assert_eq!(first_lines(&r), vec!["I adopted a cat named Miso.".to_string()]);
}

#[test]
fn only_time_words_list_that_time_newest_first() {
    let (_tmp, store) = store_with(&[
        ("old", "2023-03-20T09:00:00Z", "Today I deployed the old build."),
        ("a", "2023-03-28T08:00:00Z", "Refactored the parser."),
        ("b", "2023-03-28T10:00:00Z", "Fixed the login bug."),
        ("c", "2023-03-28T12:00:00Z", "Wrote the release notes."),
    ]);
    // Nothing searchable is left once "today" is removed: today's sessions by date, newest first,
    // even though none of them says "today" and an old one does.
    let r = search(&store, "what did I do today", "2023-03-28T20:00:00Z", "auto", 2);
    assert_eq!(first_lines(&r), vec!["Wrote the release notes.".to_string(), "Fixed the login bug.".to_string()]);
    assert_eq!(r.total_matching_sessions, 3);
    assert!(r.has_more);
    let page2 = search_memory(&store, &SearchRequest {
        query: "what did I do today".into(),
        limit: 2,
        page: 2,
        clock: clock("2023-03-28T20:00:00Z", 0),
        ..Default::default()
    })
    .unwrap();
    assert_eq!(first_lines(&page2), vec!["Refactored the parser.".to_string()]);
}

#[test]
fn a_chinese_question_of_only_time_words_lists_that_time() {
    let (_tmp, store) = store_with(&[
        ("a", "2023-03-28T08:00:00Z", "Refactored the parser."),
        ("b", "2023-03-28T10:00:00Z", "Fixed the login bug."),
        ("c", "2023-03-28T12:00:00Z", "Wrote the release notes."),
    ]);
    let r = search(&store, "我今天做了什么", "2023-03-28T20:00:00Z", "auto", 2);
    assert_eq!(first_lines(&r), vec!["Wrote the release notes.".to_string(), "Fixed the login bug.".to_string()]);
    assert_eq!((r.total_matching_sessions, r.has_more), (3, true));
}

#[test]
fn a_repeated_word_is_noted_once() {
    let (_tmp, store) = store_with(&[(
        "s",
        "2023-03-02T09:00:00Z",
        "yesterday yesterday yesterday yesterday and the rollback happened yesterday, then on March 1st again",
    )]);
    let r = search(&store, "rollback", "2023-03-03T09:00:00Z", "auto", 8);
    let dates = &r.hits[0].windows[0].dates;
    assert_eq!(dates.iter().filter(|d| d.text == "yesterday").count(), 1, "{dates:?}");
    assert!(dates.iter().any(|d| d.text == "March 1st"), "{dates:?}");
}

#[test]
fn the_time_window_tips_the_balance_but_does_not_filter() {
    // Equal keyword evidence: the session inside the window ranks first.
    let (_tmp, store) = store_with(&[
        ("old", "2023-01-05T09:00:00Z", "Reached a milestone on the project."),
        ("new", "2023-03-27T09:00:00Z", "Reached a milestone on the project too."),
    ]);
    let r = search(&store, "milestone yesterday", "2023-03-28T20:00:00Z", "auto", 1);
    assert_eq!(first_lines(&r), vec!["Reached a milestone on the project too.".to_string()]);
    let r = search(&store, "milestone yesterday", "2023-03-28T20:00:00Z", "off", 1);
    assert_eq!(first_lines(&r), vec!["Reached a milestone on the project.".to_string()]);

    // The latest-update slot does not evict an in-window keyword hit.
    let (_tmp, store) = store_with(&[
        ("w1", "2023-03-12T09:00:00Z", "alpha beta in the first review."),
        ("w2", "2023-03-13T09:00:00Z", "alpha beta in the second review."),
        ("now", "2023-03-28T09:00:00Z", "alpha beta again today."),
    ]);
    // "two weeks ago" on March 28 is March 11..17, searched as March 8..20.
    let r = search(&store, "alpha beta two weeks ago", "2023-03-28T20:00:00Z", "auto", 2);
    let lines = first_lines(&r);
    assert!(lines.iter().all(|l| l.contains("review")), "{lines:?}");
}

#[test]
fn strict_mode_is_not_satisfied_by_time_alone() {
    let (_tmp, store) = store_with(&[
        ("a", "2023-03-27T09:00:00Z", "alpha only here."),
        ("b", "2023-03-27T10:00:00Z", "Something unrelated."),
    ]);
    let r = search_memory(&store, &SearchRequest {
        query: "alpha beta yesterday".into(),
        mode: "all".into(),
        clock: clock("2023-03-28T20:00:00Z", 0),
        ..Default::default()
    })
    .unwrap();
    assert_eq!(r.total_matching_sessions, 0);
    assert_eq!(r.match_mode, "partial_fallback");
    assert_eq!(r.partial_hits.len(), 1);
    assert!(r.partial_hits[0].windows[0].excerpt.contains("alpha only"));
}

#[test]
fn time_off_also_drops_resolved_dates() {
    let (_tmp, store) = store_with(&[("late", "2023-03-01T20:00:00Z", "My laptop died yesterday.")]);
    let r = search(&store, "laptop", "2023-03-03T01:00:00Z", "off", 8);
    assert!(r.hits[0].windows[0].dates.is_empty());
    assert_eq!(r.hits[0].windows[0].days_ago, None);
}

#[test]
fn many_time_words_stay_inside_the_budget() {
    let (_tmp, store) = fixture();
    let query = format!("milestone {}", "today ".repeat(300));
    let r = search(&store, &query, "2023-03-28T20:35:00Z", "auto", 8);
    assert!(r.time_window.as_ref().unwrap().mentions.len() <= 6);
    assert!(serde_json::to_vec(&r).unwrap().len() <= tbrain_core::search::SEARCH_JSON_BUDGET);
}

#[test]
fn a_neighbouring_turn_is_not_dated_by_this_message() {
    // U1 on March 1 says "yesterday"; the keyword is in a reply written on March 2. U1 is shown
    // as the reply's context, but its "yesterday" is not resolved against March 2.
    let tmp = tempfile::tempdir().unwrap();
    let store = ProjectStore::new(tmp.path(), "t", "T");
    store.append_message("pi", "s", "user", "We deployed yesterday.", parse_flexible_timestamp("2023-03-01T09:00:00Z").unwrap()).unwrap();
    store.append_message("pi", "s", "assistant", "The rollback plan is ready.", parse_flexible_timestamp("2023-03-02T09:00:00Z").unwrap()).unwrap();
    let r = search(&store, "rollback", "2023-03-03T09:00:00Z", "auto", 8);
    let w = &r.hits[0].windows[0];
    assert_eq!(w.context.as_ref().unwrap().text, "We deployed yesterday.");
    assert!(w.dates.is_empty(), "{:?}", w.dates);
}

/// Latency on a large store: `cargo test --release -p tbrain-core --test search_time -- --ignored --nocapture`.
#[test]
#[ignore]
fn perf_large_store() {
    let tmp = tempfile::tempdir().unwrap();
    let store = ProjectStore::new(tmp.path(), "t", "T");
    let words = ["deploy", "parser", "cache", "login", "invoice", "schema", "worker", "queue", "report", "budget"];
    let start = parse_flexible_timestamp("2025-01-01T09:00:00Z").unwrap();
    let t0 = std::time::Instant::now();
    store.ensure_initialized().unwrap();
    std::fs::create_dir_all(store.root.join("sessions/2025-01")).unwrap();
    // Written as files and indexed once; appending 10000 messages one by one takes minutes.
    for s in 0..2000usize {
        let at = start + chrono::Duration::hours(4 * s as i64);
        let mut raw = format!("# Session {s}\n\n- session_id: `s{s:04}`\n- host: `pi`\n- host_session_id: `s{s}`\n- started_at: `{}`\n\n## 会话原话\n\n", at.to_rfc3339());
        for m in 0..5usize {
            let w = words[(s * 7 + m) % words.len()];
            let text = format!(
                "Session {s} note {m}: we changed the {w} module and reran the tests; {} I will check the {w} metrics again next week.",
                if m % 3 == 0 { "yesterday the build failed twice, and on March 3rd" } else { "the review went fine and" }
            );
            raw.push_str(&format!("### U{} [{}]\n{text}\n\n", m + 1, (at + chrono::Duration::minutes(m as i64)).to_rfc3339()));
        }
        std::fs::write(store.root.join(format!("sessions/2025-01/s{s:04}.md")), raw).unwrap();
    }
    tbrain_core::reindex::reindex(&store, tbrain_core::reindex::Mode::Write).unwrap();
    eprintln!("built 2000 sessions / 10000 user messages in {:?}", t0.elapsed());
    for query in ["deploy metrics", "deploy metrics last week", "what did I do last week", "上周的 deploy"] {
        let mut runs: Vec<_> = (0..5)
            .map(|_| {
                let t = std::time::Instant::now();
                search(&store, query, "2026-02-10T12:00:00Z", "auto", 12);
                t.elapsed()
            })
            .collect();
        runs.sort();
        eprintln!("{query:28} median {:?}", runs[2]);
    }
}
