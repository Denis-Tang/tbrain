//! Deterministic temporal expressions: "two weeks ago", "last Saturday", "January 24th", "上周三",
//! "3个月前" -> calendar spans, anchored on the local date the words were said.
//!
//! A pure function of (text, anchor). Nothing is stored: search derives spans on read, so the
//! rules can improve without migrating anything. Specified in docs/TIMELINE.md; the golden table
//! is crates/tbrain-core/tests/temporal_golden.tsv.

use chrono::{DateTime, Datelike, Days, FixedOffset, Local, Months, NaiveDate, Utc, Weekday};
use regex::{Captures, Regex};
use serde::Serialize;
use std::sync::OnceLock;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Grain {
    Day,
    Week,
    Month,
    Season,
    Year,
}

impl Grain {
    pub fn as_str(self) -> &'static str {
        match self {
            Grain::Day => "day",
            Grain::Week => "week",
            Grain::Month => "month",
            Grain::Season => "season",
            Grain::Year => "year",
        }
    }
}

/// Inclusive calendar span. `approx` marks vague words ("a few days ago", "on Friday").
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Span {
    pub start: NaiveDate,
    pub end: NaiveDate,
    pub grain: Grain,
    pub approx: bool,
}

impl Span {
    fn day(d: NaiveDate) -> Self {
        Self { start: d, end: d, grain: Grain::Day, approx: false }
    }
    fn new(start: NaiveDate, end: NaiveDate, grain: Grain) -> Self {
        Self { start, end, grain, approx: false }
    }
    fn approx(mut self) -> Self {
        self.approx = true;
        self
    }
    pub fn overlaps(&self, other: &Span) -> bool {
        self.start <= other.end && other.start <= self.end
    }
    pub fn contains(&self, d: NaiveDate) -> bool {
        self.start <= d && d <= self.end
    }
    /// Query-side slack: people say "last month" for five weeks ago, and LongMemEval accepts
    /// off-by-one day counts. Never applied to stored spans.
    pub fn widened(&self) -> Span {
        let pad = match self.grain {
            Grain::Day => 1,
            Grain::Week => 3,
            Grain::Month => 10,
            Grain::Season => 15,
            Grain::Year => 31,
        } + if self.approx { 2 } else { 0 };
        Span { start: sub_days(self.start, pad), end: add_days(self.end, pad), ..*self }
    }
    pub fn label(&self) -> String {
        if self.start == self.end {
            self.start.to_string()
        } else {
            format!("{}..{}", self.start, self.end)
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Mention {
    /// Byte range in the input.
    #[serde(skip)]
    pub range: (usize, usize),
    pub text: String,
    #[serde(flatten)]
    pub span: Span,
}

/// Every non-overlapping temporal expression in `text`, left to right.
pub fn mentions(text: &str, anchor: NaiveDate) -> Vec<Mention> {
    let mut found: Vec<(usize, usize, usize, Span)> = Vec::new();
    for (order, rule) in rules().iter().enumerate() {
        for caps in rule.re.captures_iter(text) {
            // Group `t`, when present, is the expression itself; the rest is context that was
            // only matched to be rejected ("当前天气" is not "前天").
            let m = caps.name("t").unwrap_or_else(|| caps.get(0).expect("group 0"));
            if let Some(span) = (rule.apply)(&caps, anchor) {
                if span.start <= span.end {
                    found.push((m.start(), m.end(), order, span));
                }
            }
        }
    }
    // Of overlapping candidates the most precise wins ("during 2022-05-17" is a day, not 2022;
    // "by March 15, 2022" is not "by March"), then the longest, then the leftmost, then the
    // earlier rule; deterministic and overlap-free.
    found.sort_by(|a, b| {
        (a.3.end - a.3.start)
            .cmp(&(b.3.end - b.3.start))
            .then((b.1 - b.0).cmp(&(a.1 - a.0)))
            .then(a.0.cmp(&b.0))
            .then(a.2.cmp(&b.2))
    });
    // Accepted ranges by start; they never overlap, so the neighbours on either side decide.
    let mut taken = std::collections::BTreeMap::<usize, (usize, Span)>::new();
    for (start, end, _, span) in found {
        let before = taken.range(..end).next_back().is_some_and(|(_, (e, _))| *e > start);
        if !before {
            taken.insert(start, (end, span));
        }
    }
    taken
        .into_iter()
        .map(|(start, (end, span))| Mention { range: (start, end), text: text[start..end].trim().to_string(), span })
        .collect()
}

// ---------------------------------------------------------------------------------------------
// Clock. `TBRAIN_NOW` (RFC 3339) and `TBRAIN_TZ` ("UTC", "+08:00") pin both for tests and benches.

/// Where calendar dates are read. `Local` asks the system for each instant, so a winter message
/// in a daylight-saving zone gets its winter offset.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Zone {
    Local,
    Fixed(FixedOffset),
}

impl Zone {
    pub fn date(self, t: DateTime<Utc>) -> NaiveDate {
        match self {
            Zone::Local => t.with_timezone(&Local).date_naive(),
            Zone::Fixed(offset) => t.with_timezone(&offset).date_naive(),
        }
    }
}

/// `TBRAIN_TZ` ("UTC", "+08:00", "-05:30") or the system zone; an unreadable value is ignored.
pub fn zone() -> Zone {
    match std::env::var("TBRAIN_TZ").ok().as_deref().map(str::trim) {
        Some("UTC" | "utc" | "Z" | "z") => Zone::Fixed(FixedOffset::east_opt(0).expect("zero offset")),
        Some(spec) if !spec.is_empty() => parse_offset(spec).map_or(Zone::Local, Zone::Fixed),
        _ => Zone::Local,
    }
}

fn parse_offset(spec: &str) -> Option<FixedOffset> {
    let (sign, rest) = match spec.as_bytes().first()? {
        b'+' => (1, &spec[1..]),
        b'-' => (-1, &spec[1..]),
        _ => return None,
    };
    let (h, m) = rest.split_once(':').unwrap_or((rest, "0"));
    if h.is_empty() || h.len() > 2 || m.len() > 2 {
        return None;
    }
    let (h, m) = (h.parse::<i32>().ok()?, m.parse::<i32>().ok()?);
    if !(0..=23).contains(&h) || !(0..=59).contains(&m) {
        return None;
    }
    FixedOffset::east_opt(sign * (h * 3600 + m * 60))
}

pub fn now() -> DateTime<Utc> {
    std::env::var("TBRAIN_NOW")
        .ok()
        .and_then(|raw| DateTime::parse_from_rfc3339(raw.trim()).ok())
        .map(|t| t.with_timezone(&Utc))
        .unwrap_or_else(Utc::now)
}

/// Local calendar date of an instant.
pub fn local_date(t: DateTime<Utc>, zone: Zone) -> NaiveDate {
    zone.date(t)
}

// ---------------------------------------------------------------------------------------------
// Calendar helpers.

fn add_days(d: NaiveDate, n: u64) -> NaiveDate {
    d.checked_add_days(Days::new(n)).unwrap_or(NaiveDate::MAX)
}
fn sub_days(d: NaiveDate, n: u64) -> NaiveDate {
    d.checked_sub_days(Days::new(n)).unwrap_or(NaiveDate::MIN)
}
fn shift_days(d: NaiveDate, n: i64) -> NaiveDate {
    if n >= 0 { add_days(d, n as u64) } else { sub_days(d, n.unsigned_abs()) }
}
fn shift_months(d: NaiveDate, n: i32) -> NaiveDate {
    let r = if n >= 0 {
        d.checked_add_months(Months::new(n as u32))
    } else {
        d.checked_sub_months(Months::new(n.unsigned_abs()))
    };
    r.unwrap_or(d)
}
fn week_start(d: NaiveDate) -> NaiveDate {
    sub_days(d, d.weekday().num_days_from_monday() as u64)
}
fn week(d: NaiveDate) -> Span {
    let s = week_start(d);
    Span::new(s, add_days(s, 6), Grain::Week)
}
fn month(y: i32, m: u32) -> Option<Span> {
    let first = NaiveDate::from_ymd_opt(y, m, 1)?;
    let last = shift_days(shift_months(first, 1), -1);
    Some(Span::new(first, last, Grain::Month))
}
fn year(y: i32) -> Option<Span> {
    Some(Span::new(NaiveDate::from_ymd_opt(y, 1, 1)?, NaiveDate::from_ymd_opt(y, 12, 31)?, Grain::Year))
}

#[derive(Clone, Copy, PartialEq)]
enum Rel {
    Last,
    Next,
    Closest,
    /// Containing the anchor, else the latest before it: "in July" in a memory is usually past.
    Recent,
}

/// Picks one occurrence of a recurring span: the latest that ended before the anchor, the
/// earliest that starts after it, or the one containing / closest to it (ties go to the past).
fn pick(anchor: NaiveDate, cands: impl IntoIterator<Item = Span>, rel: Rel) -> Option<Span> {
    let cands: Vec<Span> = cands.into_iter().collect();
    match rel {
        Rel::Last => cands.into_iter().filter(|s| s.end < anchor).max_by_key(|s| s.start),
        Rel::Next => cands.into_iter().filter(|s| s.start > anchor).min_by_key(|s| s.start),
        Rel::Closest => cands.into_iter().min_by_key(|s| {
            let dist = if s.contains(anchor) {
                0
            } else if s.end < anchor {
                (anchor - s.end).num_days()
            } else {
                (s.start - anchor).num_days()
            };
            (dist, s.start > anchor, s.start)
        }),
        Rel::Recent => cands.into_iter().filter(|s| s.start <= anchor).max_by_key(|s| s.start),
    }
}

fn around_years(anchor: NaiveDate, f: impl Fn(i32) -> Option<Span>) -> Vec<Span> {
    (anchor.year() - 2..=anchor.year() + 2).filter_map(f).collect()
}

/// A month and day without a year: the occurrence closest to the anchor.
fn month_day(anchor: NaiveDate, m: u32, d: u32, y: Option<i32>, rel: Rel) -> Option<Span> {
    match y {
        Some(y) => NaiveDate::from_ymd_opt(y, m, d).map(Span::day),
        None => pick(anchor, around_years(anchor, |y| NaiveDate::from_ymd_opt(y, m, d).map(Span::day)), rel),
    }
}

fn weekday_near(anchor: NaiveDate, wd: Weekday, rel: Rel) -> Option<Span> {
    pick(anchor, (-8..=8).map(|n| shift_days(anchor, n)).filter(|d| d.weekday() == wd).map(Span::day), rel)
}

fn in_week(week_of: NaiveDate, wd: Weekday) -> Span {
    Span::day(add_days(week_start(week_of), wd.num_days_from_monday() as u64))
}

fn weekend(week_of: NaiveDate) -> Span {
    let s = week_start(week_of);
    Span::new(add_days(s, 5), add_days(s, 6), Grain::Day)
}

/// Meteorological seasons, northern hemisphere. Winter `y` runs from December `y` to February `y+1`.
fn season(name: &str, y: i32) -> Option<Span> {
    let (m0, y0) = match name {
        "spring" => (3, y),
        "summer" => (6, y),
        "fall" | "autumn" => (9, y),
        "winter" => (12, y),
        _ => return None,
    };
    let start = NaiveDate::from_ymd_opt(y0, m0, 1)?;
    Some(Span::new(start, shift_days(shift_months(start, 3), -1), Grain::Season))
}

fn nth_weekday(y: i32, m: u32, wd: Weekday, n: u8) -> Option<NaiveDate> {
    NaiveDate::from_weekday_of_month_opt(y, m, wd, n)
}

fn last_weekday(y: i32, m: u32, wd: Weekday) -> Option<NaiveDate> {
    let last = month(y, m)?.end;
    Some(sub_days(last, ((last.weekday().num_days_from_monday() + 7 - wd.num_days_from_monday()) % 7) as u64))
}

/// Gregorian Easter Sunday (anonymous Gregorian algorithm).
fn easter(y: i32) -> Option<NaiveDate> {
    let a = y % 19;
    let b = y / 100;
    let c = y % 100;
    let d = b / 4;
    let e = b % 4;
    let f = (b + 8) / 25;
    let g = (b - f + 1) / 3;
    let h = (19 * a + b - d - g + 15) % 30;
    let i = c / 4;
    let k = c % 4;
    let l = (32 + 2 * e + 2 * i - h - k) % 7;
    let m = (a + 11 * h + 22 * l) / 451;
    let month = (h + l - 7 * m + 114) / 31;
    let day = (h + l - 7 * m + 114) % 31 + 1;
    NaiveDate::from_ymd_opt(y, month as u32, day as u32)
}

fn holiday(name: &str, y: i32) -> Option<Span> {
    let d = |m, d| NaiveDate::from_ymd_opt(y, m, d);
    let day = match name {
        "christmas eve" | "平安夜" => d(12, 24),
        "christmas" | "christmas day" | "圣诞" | "圣诞节" => d(12, 25),
        "new year's eve" | "new years eve" => d(12, 31),
        "new year's" | "new year's day" | "new years day" | "元旦" => d(1, 1),
        "valentine's" | "valentine's day" | "valentines day" | "情人节" => d(2, 14),
        "halloween" | "万圣节" => d(10, 31),
        "independence day" | "fourth of july" => d(7, 4),
        "thanksgiving" | "感恩节" => nth_weekday(y, 11, Weekday::Thu, 4),
        "easter" | "easter sunday" => easter(y),
        "memorial day" => last_weekday(y, 5, Weekday::Mon),
        "labor day" => nth_weekday(y, 9, Weekday::Mon, 1),
        "mother's day" => nth_weekday(y, 5, Weekday::Sun, 2),
        "father's day" => nth_weekday(y, 6, Weekday::Sun, 3),
        "国庆" | "国庆节" => return Some(Span::new(d(10, 1)?, d(10, 7)?, Grain::Day)),
        "劳动节" => return Some(Span::new(d(5, 1)?, d(5, 5)?, Grain::Day)),
        _ => None,
    }?;
    Some(Span::day(day))
}

// ---------------------------------------------------------------------------------------------
// Words.

fn month_number(word: &str) -> Option<u32> {
    let w = word.to_ascii_lowercase();
    let w = w.trim_end_matches('.');
    Some(match w {
        "january" | "jan" => 1,
        "february" | "feb" => 2,
        "march" | "mar" => 3,
        "april" | "apr" => 4,
        "may" => 5,
        "june" | "jun" => 6,
        "july" | "jul" => 7,
        "august" | "aug" => 8,
        "september" | "sept" | "sep" => 9,
        "october" | "oct" => 10,
        "november" | "nov" => 11,
        "december" | "dec" => 12,
        _ => return None,
    })
}

fn weekday_en(word: &str) -> Option<Weekday> {
    Some(match word.to_ascii_lowercase().as_str() {
        "monday" => Weekday::Mon,
        "tuesday" => Weekday::Tue,
        "wednesday" => Weekday::Wed,
        "thursday" => Weekday::Thu,
        "friday" => Weekday::Fri,
        "saturday" => Weekday::Sat,
        "sunday" => Weekday::Sun,
        _ => return None,
    })
}

fn weekday_zh(c: &str) -> Option<Weekday> {
    Some(match c {
        "一" => Weekday::Mon,
        "二" => Weekday::Tue,
        "三" => Weekday::Wed,
        "四" => Weekday::Thu,
        "五" => Weekday::Fri,
        "六" => Weekday::Sat,
        "日" | "天" => Weekday::Sun,
        _ => return None,
    })
}

/// English counts as (low, high, vague).
fn count_en(word: &str) -> Option<(u32, u32, bool)> {
    let w = word.to_ascii_lowercase();
    if let Ok(n) = w.parse::<u32>() {
        return Some((n, n, false));
    }
    Some(match w.as_str() {
        "a" | "an" | "one" => (1, 1, false),
        "two" => (2, 2, false),
        "three" => (3, 3, false),
        "four" => (4, 4, false),
        "five" => (5, 5, false),
        "six" => (6, 6, false),
        "seven" => (7, 7, false),
        "eight" => (8, 8, false),
        "nine" => (9, 9, false),
        "ten" => (10, 10, false),
        "eleven" => (11, 11, false),
        "twelve" => (12, 12, false),
        "a couple of" | "a couple" | "couple of" => (2, 3, true),
        "a few" | "few" => (2, 5, true),
        "several" => (3, 7, true),
        _ => return None,
    })
}

/// Chinese numerals up to 99, digits, 几 (vague) and 两.
fn count_zh(word: &str) -> Option<(u32, u32, bool)> {
    if let Ok(n) = word.parse::<u32>() {
        return Some((n, n, false));
    }
    if word == "几" {
        return Some((2, 6, true));
    }
    let digit = |c: char| "零一二三四五六七八九".find(c).map(|i| (i / 3) as u32).or((c == '两').then_some(2));
    let chars: Vec<char> = word.chars().collect();
    let n = match chars.as_slice() {
        ['十'] => 10,
        [a] => digit(*a)?,
        ['十', b] => 10 + digit(*b)?,
        [a, '十'] => digit(*a)? * 10,
        [a, '十', b] => digit(*a)? * 10 + digit(*b)?,
        _ => return None,
    };
    Some((n, n, false))
}

#[derive(Clone, Copy)]
enum Unit {
    Day,
    Week,
    Month,
    Year,
}

fn unit_en(word: &str) -> Unit {
    match word.to_ascii_lowercase().trim_end_matches('s') {
        "week" => Unit::Week,
        "month" => Unit::Month,
        "year" => Unit::Year,
        _ => Unit::Day,
    }
}

fn unit_zh(word: &str) -> Unit {
    if word.contains('月') {
        Unit::Month
    } else if word.contains('年') {
        Unit::Year
    } else if word.contains('周') || word.contains("星期") || word.contains("礼拜") {
        Unit::Week
    } else {
        Unit::Day
    }
}

fn back(anchor: NaiveDate, n: u32, unit: Unit) -> NaiveDate {
    match unit {
        Unit::Day => sub_days(anchor, n as u64),
        Unit::Week => sub_days(anchor, 7 * n as u64),
        Unit::Month => shift_months(anchor, -(n as i32)),
        Unit::Year => shift_months(anchor, -12 * n as i32),
    }
}

/// "N units ago": a point N units back, blurred by half a unit beyond days.
fn ago(anchor: NaiveDate, (lo, hi, vague): (u32, u32, bool), unit: Unit) -> Span {
    let (pad, grain) = match unit {
        Unit::Day => (0, Grain::Day),
        Unit::Week => (3, Grain::Week),
        Unit::Month => (15, Grain::Month),
        Unit::Year => (182, Grain::Year),
    };
    let span = Span::new(sub_days(back(anchor, hi, unit), pad), add_days(back(anchor, lo, unit), pad).min(anchor), grain);
    if vague { span.approx() } else { span }
}

/// "the past N units": from N units back up to the anchor.
fn past(anchor: NaiveDate, (_, hi, vague): (u32, u32, bool), unit: Unit) -> Span {
    let grain = match unit {
        Unit::Day | Unit::Week => Grain::Day,
        Unit::Month => Grain::Month,
        Unit::Year => Grain::Year,
    };
    let span = Span::new(back(anchor, hi, unit), anchor, grain);
    if vague { span.approx() } else { span }
}

fn rel_of(word: &str) -> Rel {
    let w = word.to_ascii_lowercase();
    if w.contains("last") || w.contains("past") || w.contains("previous") || w == "on" {
        Rel::Last
    } else if w.contains("next") || w.contains("coming") {
        Rel::Next
    } else {
        Rel::Closest
    }
}

/// Month and season words: "this summer" is the coming one, "in the summer" the recent one.
fn rel_in(word: &str) -> Rel {
    match word.to_ascii_lowercase().as_str() {
        "in" | "in the" | "during" | "during the" | "over the" | "since" | "of" => Rel::Recent,
        w => rel_of(w),
    }
}

fn year_cap(caps: &Captures, i: usize) -> Option<i32> {
    caps.get(i).and_then(|m| m.as_str().parse().ok()).map(|y: i32| if y < 100 { 2000 + y } else { y })
}

// ---------------------------------------------------------------------------------------------
// Rules. Each regex is tried over the whole text; overlaps are resolved in `mentions`.

struct Rule {
    re: Regex,
    apply: fn(&Captures, NaiveDate) -> Option<Span>,
}

const NUM_EN: &str = r"(\d{1,3}|a couple of|a couple|couple of|a few|several|an|a|one|two|three|four|five|six|seven|eight|nine|ten|eleven|twelve)";
const MONTH_EN: &str = r"(january|february|march|april|may|june|july|august|september|october|november|december|jan\.?|feb\.?|mar\.?|apr\.?|jun\.?|jul\.?|aug\.?|sept\.?|sep\.?|oct\.?|nov\.?|dec\.?)";
const FULL_MONTH_EN: &str = r"(january|february|march|april|may|june|july|august|september|october|november|december)";
const ZNUM: &str = r"(\d{1,4}|[一二两三四五六七八九十]{1,3}|几|半)";

fn rules() -> &'static [Rule] {
    static RULES: OnceLock<Vec<Rule>> = OnceLock::new();
    RULES.get_or_init(|| {
        let r = |pattern: String, apply: fn(&Captures, NaiveDate) -> Option<Span>| Rule {
            re: Regex::new(&pattern).expect("temporal rule compiles"),
            apply,
        };
        vec![
            // --- English, anchored on the day itself.
            r(r"(?i)\b(?:today|tonight|this (?:morning|afternoon|evening)|earlier today)\b".into(), |_, a| Some(Span::day(a))),
            r(r"(?i)\bthe day before yesterday\b".into(), |_, a| Some(Span::day(sub_days(a, 2)))),
            r(r"(?i)\b(?:yesterday|last night)\b".into(), |_, a| Some(Span::day(sub_days(a, 1)))),
            r(r"(?i)\bthe day after tomorrow\b".into(), |_, a| Some(Span::day(add_days(a, 2)))),
            r(r"(?i)\btomorrow\b".into(), |_, a| Some(Span::day(add_days(a, 1)))),
            r(format!(r"(?i)\b{NUM_EN} (days?|weeks?|months?|years?) (?:ago|back)\b"), |c, a| {
                Some(ago(a, count_en(&c[1])?, unit_en(&c[2])))
            }),
            r(format!(r"(?i)\b(?:the )?(?:past|last|previous) {NUM_EN} (days?|weeks?|months?|years?)\b"), |c, a| {
                Some(past(a, count_en(&c[1])?, unit_en(&c[2])))
            }),
            r(r"(?i)\b(this past|this coming|the past|the previous|last|this|next|past|previous|coming) (week|weekend|month|year)\b".into(), |c, a| {
                let which = c[1].to_ascii_lowercase();
                let rolling = which == "past" || which == "the past" || which == "this past";
                let step: i64 = match rel_of(&which) {
                    Rel::Last => -1,
                    Rel::Next => 1,
                    Rel::Closest | Rel::Recent => 0,
                };
                match c[2].to_ascii_lowercase().as_str() {
                    "week" if rolling => Some(Span::new(sub_days(a, 7), a, Grain::Day)),
                    "week" => Some(week(shift_days(a, 7 * step))),
                    "weekend" => Some(weekend(shift_days(a, 7 * step))),
                    "month" if rolling => Some(Span::new(shift_months(a, -1), a, Grain::Month)),
                    "month" => {
                        let m = shift_months(NaiveDate::from_ymd_opt(a.year(), a.month(), 1)?, step as i32);
                        month(m.year(), m.month())
                    }
                    "year" if rolling => Some(Span::new(shift_months(a, -12), a, Grain::Year)),
                    _ => year(a.year() + step as i32),
                }
            }),
            r(r"(?i)\b(this past|this coming|last|past|next|coming|this|on) (monday|tuesday|wednesday|thursday|friday|saturday|sunday)\b".into(), |c, a| {
                let wd = weekday_en(&c[2])?;
                let which = c[1].to_ascii_lowercase();
                match which.as_str() {
                    "this" => Some(in_week(a, wd)),
                    "on" => weekday_near(a, wd, Rel::Last).map(Span::approx),
                    _ => weekday_near(a, wd, rel_of(&which)),
                }
            }),
            r(format!(r"(?i)\b{MONTH_EN} (\d{{1,2}})(?:st|nd|rd|th)?(?:,? (\d{{4}}))?\b"), |c, a| {
                month_day(a, month_number(&c[1])?, c[2].parse().ok()?, year_cap(c, 3), Rel::Closest)
            }),
            r(format!(r"(?i)\b(?:the )?(\d{{1,2}})(?:st|nd|rd|th)? (?:of )?{MONTH_EN}(?:,? (\d{{4}}))?\b"), |c, a| {
                month_day(a, month_number(&c[2])?, c[1].parse().ok()?, year_cap(c, 3), Rel::Closest)
            }),
            r(format!(r"(?i)\b(early|mid|late)[ -]{FULL_MONTH_EN}(?:,? (?:of )?(\d{{4}}))?\b"), |c, a| {
                let m = month_number(&c[2])?;
                let whole = match year_cap(c, 3) {
                    Some(y) => month(y, m)?,
                    None => pick(a, around_years(a, |y| month(y, m)), Rel::Closest)?,
                };
                let (from, to) = match c[1].to_ascii_lowercase().as_str() {
                    "early" => (1, 10),
                    "mid" => (11, 20),
                    _ => (21, whole.end.day()),
                };
                Some(Span::new(whole.start.with_day(from)?, whole.start.with_day(to)?, Grain::Day).approx())
            }),
            r(format!(r"(?i)\b(last|this|next|in|since|during|until|by|of) {FULL_MONTH_EN}(?:,? (?:of )?(\d{{4}}))?\b"), |c, a| {
                let m = month_number(&c[2])?;
                match year_cap(c, 3) {
                    Some(y) => month(y, m),
                    None => pick(a, around_years(a, |y| month(y, m)), rel_in(&c[1])),
                }
            }),
            r(format!(r"(?i)\b{FULL_MONTH_EN},? (?:of )?((?:19|20)\d{{2}})\b"), |c, _| month(year_cap(c, 2)?, month_number(&c[1])?)),
            r(r"(?-u:\b)((?:19|20)\d{2})[-/](\d{1,2})[-/](\d{1,2})(?-u:\b)".into(), |c, _| {
                NaiveDate::from_ymd_opt(c[1].parse().ok()?, c[2].parse().ok()?, c[3].parse().ok()?).map(Span::day)
            }),
            r(r"(?i)\b(?:on|by|since|until|from|before|after) (\d{1,2})/(\d{1,2})(?:/(\d{4}|\d{2}))?\b".into(), |c, a| {
                month_day(a, c[1].parse().ok()?, c[2].parse().ok()?, year_cap(c, 3), Rel::Closest)
            }),
            r(r"(?i)\b(?:in|since|during|until|by|back in|early|late) ((?:19|20)\d{2})\b".into(), |c, _| year(year_cap(c, 1)?)),
            r(r"(?i)\b(this past|this coming|last|this|next|in the|in|during the|during|over the|early|late) (spring|summer|fall|autumn|winter)(?:,? (?:of )?((?:19|20)\d{2}))?\b".into(), |c, a| {
                let name = c[2].to_ascii_lowercase();
                match year_cap(c, 3) {
                    Some(y) => season(&name, y),
                    None => pick(a, around_years(a, |y| season(&name, y)), rel_in(&c[1])),
                }
            }),
            r(r"(?i)\b(spring|summer|fall|autumn|winter),? (?:of )?((?:19|20)\d{2})\b".into(), |c, _| {
                season(&c[1].to_ascii_lowercase(), year_cap(c, 2)?)
            }),
            r(r"(?i)\b(?:(this past|last|this|next) )?(christmas eve|christmas day|christmas|new year[’']?s eve|new year[’']?s day|new year[’']?s|valentine[’']?s day|valentine[’']?s|halloween|thanksgiving|easter sunday|easter|independence day|fourth of july|memorial day|labor day|mother[’']?s day|father[’']?s day)\b".into(), |c, a| {
                let name = c[2].to_ascii_lowercase().replace('’', "'").replace("new years", "new year's");
                let rel = c.get(1).map_or(Rel::Closest, |w| rel_of(w.as_str()));
                pick(a, around_years(a, |y| holiday(&name, y)), rel)
            }),
            // --- Chinese.
            r(format!(r"(?P<pre>{ZH_PRE})?(?P<t>大前天|前天|昨天|昨晚|昨日|昨儿|今天|今日|今晚|今早|今儿|刚才|刚刚|明天|明早|明晚|明日|后天)"), |c, a| {
                if zh_part_of_word(c) {
                    return None;
                }
                let offset = match &c["t"] {
                    "大前天" => -3,
                    "前天" => -2,
                    "昨天" | "昨晚" | "昨日" | "昨儿" => -1,
                    "明天" | "明早" | "明晚" | "明日" => 1,
                    "后天" => 2,
                    _ => 0,
                };
                Some(Span::day(shift_days(a, offset)))
            }),
            r(format!(r"{ZNUM}(天|日|周|个?星期|个?礼拜|个月|年)(?:之|以)?前"), |c, a| {
                let unit = unit_zh(&c[2]);
                match &c[1] {
                    "半" => match unit {
                        Unit::Month => Some(ago(a, (15, 15, true), Unit::Day)),
                        Unit::Year => Some(ago(a, (6, 6, true), Unit::Month)),
                        _ => None,
                    },
                    n => Some(ago(a, count_zh(n)?, unit)),
                }
            }),
            r(format!(r"(?:过去|最近|近)(?:的)?{ZNUM}(天|周|个?星期|个?礼拜|个月|年)"), |c, a| {
                Some(past(a, count_zh(&c[1])?, unit_zh(&c[2])))
            }),
            r(format!(r"(?P<pre>{ZH_PRE})?(?P<t>前几天|前两天|这几天|这两天|最近几天|过去几天)"), |c, a| {
                if zh_part_of_word(c) {
                    return None;
                }
                Some(match &c["t"] {
                    "前几天" => Span::new(sub_days(a, 6), sub_days(a, 2), Grain::Day).approx(),
                    "前两天" => Span::new(sub_days(a, 3), sub_days(a, 1), Grain::Day).approx(),
                    _ => Span::new(sub_days(a, 4), a, Grain::Day).approx(),
                })
            }),
            r(r"(上上|上|这|本|下下|下)个?(?:周|星期|礼拜)([一二三四五六日天末])?".into(), |c, a| {
                let step: i64 = match &c[1] {
                    "上上" => -2,
                    "上" => -1,
                    "下" => 1,
                    "下下" => 2,
                    _ => 0,
                };
                let base = shift_days(a, 7 * step);
                Some(match c.get(2).map(|m| m.as_str()) {
                    None => week(base),
                    Some("末") => weekend(base),
                    Some(d) => in_week(base, weekday_zh(d)?),
                })
            }),
            r(r"(?P<pre>[个0-9一二两三四五六七八九十几半每])?(?P<t>(?P<rel>上上|上|这|本|下)?个?月(?P<part>初|中|底|末)?)".into(), |c, a| {
                // A bare 月, a duration (三个月中) or a habit (每月底) is not a date.
                if c.name("rel").is_none() && (c.name("part").is_none() || c.name("pre").is_some()) {
                    return None;
                }
                let step = match c.name("rel").map_or("", |m| m.as_str()) {
                    "上上" => -2,
                    "上" => -1,
                    "下" => 1,
                    _ => 0,
                };
                let first = shift_months(NaiveDate::from_ymd_opt(a.year(), a.month(), 1)?, step);
                month_part(month(first.year(), first.month())?, c.name("part").map(|m| m.as_str()))
            }),
            r(format!(r"{ZNUM}月(初|中|底|末)"), |c, a| {
                let (m, _, false) = count_zh(&c[1])? else { return None };
                month_part(pick(a, around_years(a, |y| month(y, m)), Rel::Closest)?, Some(&c[2]))
            }),
            r(format!(r"(前年|去年|今年|明年)(?:{ZNUM}月(?:{ZNUM}[日号])?)?"), |c, a| {
                let y = a.year() + match &c[1] { "前年" => -2, "去年" => -1, "明年" => 1, _ => 0 };
                zh_date(Some(y), c.get(2).map(|m| m.as_str()), c.get(3).map(|m| m.as_str()))
            }),
            r(format!(r"((?:19|20)\d{{2}})年(?:{ZNUM}月(?:{ZNUM}[日号])?)?"), |c, _| {
                zh_date(Some(c[1].parse().ok()?), c.get(2).map(|m| m.as_str()), c.get(3).map(|m| m.as_str()))
            }),
            r(format!(r"{ZNUM}月{ZNUM}[日号]"), |c, a| {
                let (m, _, false) = count_zh(&c[1])? else { return None };
                let (d, _, false) = count_zh(&c[2])? else { return None };
                month_day(a, m, d, None, Rel::Closest)
            }),
            r(format!(r"{ZNUM}月份?"), |c, a| {
                if matches!(&c[1], "两" | "几" | "半") {
                    return None;
                }
                let (m, _, false) = count_zh(&c[1])? else { return None };
                pick(a, around_years(a, |y| month(y, m)), Rel::Closest)
            }),
            r(r"(去年|今年|明年)?的?(元旦|圣诞节?|平安夜|国庆节?|劳动节|情人节|万圣节|感恩节)".into(), |c, a| {
                let name = &c[2];
                match c.get(1).map(|m| m.as_str()) {
                    Some(w) => holiday(name, a.year() + match w { "去年" => -1, "明年" => 1, _ => 0 }),
                    None => pick(a, around_years(a, |y| holiday(name, y)), Rel::Closest),
                }
            }),
        ]
    })
}

/// Characters that, placed before a day word, make it part of another word: 当前天气, 之后天亮,
/// 如今天下, 证明天然, 之前两天. 说 is left out: "他说明天发布" is far more common than 说明+天.
const ZH_PRE: &str = "[当目之提以向面空眼跟事如至迄说证表声阐发查透光聪简标注分最然随其落先背午今前]";

fn zh_part_of_word(c: &Captures) -> bool {
    let Some(pre) = c.name("pre").map(|m| m.as_str()) else { return false };
    let word = &c["t"];
    let rejects = if word.contains("前") {
        "当目之提以向面空眼跟事"
    } else if word == "后天" {
        "之以最然随其落先背午今前"
    } else if word.starts_with('今') {
        "如至迄"
    } else if word.starts_with('明') {
        "证表阐发查透光聪简标注分"
    } else {
        ""
    };
    rejects.contains(pre)
}

/// 月初 / 月中 / 月底 within a month; None keeps the whole month.
fn month_part(whole: Span, part: Option<&str>) -> Option<Span> {
    Some(match part {
        None => whole,
        Some("初") => Span::new(whole.start, whole.start.with_day(10)?, Grain::Day).approx(),
        Some("中") => Span::new(whole.start.with_day(11)?, whole.start.with_day(20)?, Grain::Day).approx(),
        Some(_) => Span::new(whole.start.with_day(21)?, whole.end, Grain::Day).approx(),
    })
}

fn zh_date(y: Option<i32>, m: Option<&str>, d: Option<&str>) -> Option<Span> {
    let y = y?;
    let Some(m) = m else { return year(y) };
    let (m, _, false) = count_zh(m)? else { return None };
    match d {
        None => month(y, m),
        Some(d) => {
            let (d, _, false) = count_zh(d)? else { return None };
            NaiveDate::from_ymd_opt(y, m, d).map(Span::day)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(s: &str) -> NaiveDate {
        NaiveDate::parse_from_str(s, "%Y-%m-%d").unwrap()
    }

    #[test]
    fn easter_matches_known_dates() {
        for (y, want) in [(2019, "2019-04-21"), (2023, "2023-04-09"), (2024, "2024-03-31"), (2025, "2025-04-20")] {
            assert_eq!(easter(y), Some(d(want)));
        }
    }

    #[test]
    fn chinese_numerals() {
        assert_eq!(count_zh("十"), Some((10, 10, false)));
        assert_eq!(count_zh("十二"), Some((12, 12, false)));
        assert_eq!(count_zh("二十"), Some((20, 20, false)));
        assert_eq!(count_zh("三十一"), Some((31, 31, false)));
        assert_eq!(count_zh("两"), Some((2, 2, false)));
        assert_eq!(count_zh("百"), None);
    }

    #[test]
    fn offsets() {
        assert_eq!(parse_offset("+08:00"), FixedOffset::east_opt(8 * 3600));
        assert_eq!(parse_offset("-05:30"), FixedOffset::east_opt(-(5 * 3600 + 1800)));
        assert_eq!(parse_offset("8"), None);
        assert_eq!(parse_offset("+08:99"), None);
        assert_eq!(parse_offset("+2147483647:00"), None);
        assert_eq!(parse_offset("+24:00"), None);
    }
}
