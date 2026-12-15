//! Golden table and exhaustive invariants for `tbrain_core::temporal`.
use chrono::{Datelike, Days, NaiveDate, Weekday};
use tbrain_core::temporal::{mentions, Grain, Mention};

fn render(found: &[Mention]) -> String {
    if found.is_empty() {
        return "-".into();
    }
    found
        .iter()
        .map(|m| format!("{} {}{}", m.span.label(), m.span.grain.as_str(), if m.span.approx { "~" } else { "" }))
        .collect::<Vec<_>>()
        .join(" | ")
}

#[test]
fn golden_table() {
    let table = include_str!("temporal_golden.tsv");
    let mut failures = Vec::new();
    let mut rows = 0;
    for line in table.lines().filter(|l| !l.trim().is_empty() && !l.starts_with('#')) {
        let cols: Vec<&str> = line.trim_end_matches('\r').split('\t').collect();
        assert_eq!(cols.len(), 3, "bad row: {line}");
        let anchor = NaiveDate::parse_from_str(cols[0], "%Y-%m-%d").unwrap();
        let got = render(&mentions(cols[1], anchor));
        rows += 1;
        if got != cols[2] {
            failures.push(format!("{} | {:?}\n    want {}\n    got  {}", cols[0], cols[1], cols[2], got));
        }
    }
    assert!(rows > 100);
    assert!(failures.is_empty(), "{} of {rows} rows differ:\n{}", failures.len(), failures.join("\n"));
}

/// Every day from December 2019 through January 2026: leap years, year ends, every weekday.
fn anchors() -> impl Iterator<Item = NaiveDate> {
    let start = NaiveDate::from_ymd_opt(2019, 12, 1).unwrap();
    (0..365 * 6 + 60).map(move |n| start.checked_add_days(Days::new(n)).unwrap())
}

fn one(text: &str, anchor: NaiveDate) -> Mention {
    let found = mentions(text, anchor);
    assert_eq!(found.len(), 1, "{text:?} at {anchor}: {found:?}");
    found.into_iter().next().unwrap()
}

#[test]
fn every_anchor_keeps_the_invariants() {
    let days = [
        (Weekday::Mon, "monday", "一"),
        (Weekday::Tue, "tuesday", "二"),
        (Weekday::Wed, "wednesday", "三"),
        (Weekday::Thu, "thursday", "四"),
        (Weekday::Fri, "friday", "五"),
        (Weekday::Sat, "saturday", "六"),
        (Weekday::Sun, "sunday", "日"),
    ];
    for a in anchors() {
        let monday = a - Days::new(a.weekday().num_days_from_monday() as u64);
        assert_eq!(one("yesterday", a).span.start, a.pred_opt().unwrap());
        assert_eq!(one("昨天", a).span.start, a.pred_opt().unwrap());
        for n in [1u64, 2, 9, 31, 60] {
            assert_eq!(one(&format!("{n} days ago"), a).span.start, a - Days::new(n));
            assert_eq!(one(&format!("{n}天前"), a).span.start, a - Days::new(n));
        }
        for (wd, en, zh) in days {
            let last = one(&format!("last {en}"), a).span;
            assert!(last.start < a && (a - last.start).num_days() <= 7 && last.start.weekday() == wd, "last {en} at {a}");
            let next = one(&format!("next {en}"), a).span;
            assert!(next.start > a && (next.start - a).num_days() <= 7 && next.start.weekday() == wd, "next {en} at {a}");
            let zh_last = one(&format!("上周{zh}"), a).span;
            assert_eq!(zh_last.start.weekday(), wd);
            assert_eq!((monday - zh_last.start).num_days(), 7 - wd.num_days_from_monday() as i64, "上周{zh} at {a}");
        }
        let lw = one("last week", a).span;
        assert!(lw.end < monday && (monday - lw.start).num_days() == 7);
        let lm = one("last month", a).span;
        assert!(lm.end < a && lm.start.day() == 1 && lm.end.succ_opt().unwrap().day() == 1);
        assert_eq!(lm.end.succ_opt().unwrap().month(), a.month());
        let name = ["January", "May", "September", "December"][a.ordinal0() as usize % 4];
        let md = one(&format!("{name} {}", 1 + a.day() % 28), a).span;
        assert!((md.start - a).num_days().abs() <= 183, "month-day at {a}: {md:?}");
        for text in ["two weeks ago", "a month ago", "上个月", "去年", "last summer", "this winter", "Thanksgiving", "Easter", "国庆"] {
            let m = one(text, a);
            assert!(m.span.start <= m.span.end, "{text} at {a}");
            assert_eq!(mentions(text, a), vec![m], "{text} not deterministic");
        }
        for text in ["last summer", "last Christmas", "last March"] {
            assert!(one(text, a).span.end < a, "{text} at {a}");
        }
        assert_eq!(one("last summer", a).span.grain, Grain::Season);
    }
}

#[test]
fn many_mentions_resolve_in_near_linear_time() {
    let text = "today ".repeat(20_000);
    let t = std::time::Instant::now();
    let found = mentions(&text, NaiveDate::from_ymd_opt(2023, 3, 9).unwrap());
    assert_eq!(found.len(), 20_000);
    assert!(t.elapsed() < std::time::Duration::from_secs(5), "{:?}", t.elapsed());
}

#[test]
fn ranges_point_into_the_text() {
    let text = "Ich habe — I said yesterday and 上周三 again";
    let found = mentions(text, NaiveDate::from_ymd_opt(2023, 3, 9).unwrap());
    assert_eq!(found.len(), 2);
    for m in found {
        assert_eq!(&text[m.range.0..m.range.1], m.text);
    }
}
