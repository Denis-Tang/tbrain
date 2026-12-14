//! docs/TIMELINE.md "搜索怎样用": time words in the query, resolved dates in the results.
use chrono::{DateTime, FixedOffset, Utc};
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

fn clock(now: &str, offset_hours: i32) -> Option<(DateTime<Utc>, FixedOffset)> {
    Some((parse_flexible_timestamp(now).unwrap(), FixedOffset::east_opt(offset_hours * 3600).unwrap()))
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
fn a_session_from_that_time_ranks_first_even_without_the_keywords() {
    let (_tmp, store) = fixture();
    let r = search(&store, "What business milestone did I mention four weeks ago?", "2023-03-28T20:35:00Z", "auto", 8);
    let lines = first_lines(&r);
    assert!(lines[0].contains("first client"), "{lines:?}");
    assert!(lines.iter().any(|l| l.contains("business milestone")), "keyword hits stay listed: {lines:?}");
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
    assert_eq!(r.chronology[0].days_ago, Some(2));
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
    assert_eq!(r.chronology[0].days_ago, Some(1));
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
fn only_time_words_falls_back_to_searching_them() {
    let (_tmp, store) = fixture();
    // Nothing searchable is left once "today" is removed; the words are searched as typed.
    let r = search(&store, "today", "2023-03-01T12:00:00Z", "auto", 8);
    assert!(first_lines(&r).iter().any(|l| l.contains("first client")));
}
