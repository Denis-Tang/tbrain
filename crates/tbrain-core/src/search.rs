//! docs/SEARCH.md: finding the user's words, the unit being a message. No model is called except
//! the optional local embedder of docs/VECTOR.md, and only when words find nothing.
use crate::origin::NOTICE;
use crate::read::{date_range, in_range, read_file, session_path, validate_role};
use crate::storage::{
    collapse_whitespace, parse_flexible_timestamp, parse_session_markdown, parse_session_with_spans, parse_source_ref,
    IndexMeta, MessageBlock, ProjectStore, SessionIndexEntry,
};
use crate::temporal::{self, Mention, Span, Zone};
use crate::text::{is_cjk, stop_word, tokenize};
use crate::vector::{self, EmbedderRef, VectorCache};
use anyhow::{bail, Result};
use chrono::{DateTime, NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, HashMap, HashSet};

/// Bytes of compact JSON one page may use.
pub const SEARCH_JSON_BUDGET: usize = 14_400;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct SearchRequest {
    pub query: String,
    /// "any": a message with any query word matches; "all": the session must hold every word.
    pub mode: String,
    pub role: String,
    pub since: Option<String>,
    pub until: Option<String>,
    /// Sessions on one page.
    pub limit: usize,
    /// Messages per session on one page.
    pub max_windows: usize,
    pub snippet_chars: usize,
    pub page: usize,
    /// "auto": time words in the query ("two weeks ago", "上周") favour messages from that time;
    /// "off": plain keyword search.
    pub time: String,
    /// Fixed "now" and zone for tests; otherwise `TBRAIN_NOW` / `TBRAIN_TZ` or the system clock.
    #[serde(skip)]
    pub clock: Option<(DateTime<Utc>, Zone)>,
    /// "auto": a local embedding model answers when words find nothing (docs/VECTOR.md).
    pub vector: String,
    /// Injected embedder for tests; otherwise the installed `tbrain-embed` helper.
    #[serde(skip)]
    pub embedder: Option<EmbedderRef>,
}

impl Default for SearchRequest {
    fn default() -> Self {
        Self {
            query: String::new(),
            mode: "any".into(),
            role: "all".into(),
            since: None,
            until: None,
            limit: 12,
            max_windows: 20,
            snippet_chars: 1200,
            page: 1,
            time: "auto".into(),
            clock: None,
            vector: "auto".into(),
            embedder: None,
        }
    }
}

/// A time expression resolved against the date its message was written.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DateNote {
    pub text: String,
    pub date: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub approx: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub days_ago: Option<i64>,
}

/// How the query's time words were read. Messages inside the window rank higher; none are dropped.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TimeWindow {
    pub today: String,
    pub mentions: Vec<DateNote>,
    pub searched: Vec<String>,
    /// Sessions in the window that also match the keywords.
    pub sessions_in_window: usize,
    /// Sessions in the window that match no keyword but are listed.
    pub listed_by_time_only: usize,
}

/// A matching session none of whose messages has been shown yet.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UnexpandedSession {
    pub session_id: String,
    pub date: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub matched_terms: Vec<String>,
}

/// Messages that match the words of the query, and how many of them pages up to this one showed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Count {
    pub matched: usize,
    pub shown: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SearchResult {
    pub coverage_summary: String,
    pub page: usize,
    pub has_more: bool,
    pub user_messages: Count,
    pub assistant_messages: Count,
    pub total_sessions_scanned: usize,
    pub total_matching_sessions: usize,
    pub match_mode: String,
    pub hits: Vec<SearchHit>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub partial_hits: Vec<SearchHit>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unexpanded_sessions: Vec<UnexpandedSession>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub time_window: Option<TimeWindow>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vector: Option<VectorNote>,
}

/// Why the vector fallback was considered and what it did.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VectorNote {
    /// "no_match": no message has any word of the query; "cross_language": none of its Chinese
    /// words occurs in this memory.
    pub reason: String,
    pub used: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Messages found by meaning alone (marked `by_meaning`), after everything found by words.
    pub added: usize,
    /// Messages left without a vector this time (first run on a large project); see `tbrain vector warm`.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub uncomputed: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SearchHit {
    pub session_id: String,
    pub title: String,
    pub date: String,
    pub path: String,
    /// Best message first.
    pub windows: Vec<SearchWindow>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SearchWindow {
    pub block_id: String,
    pub role: String,
    pub timestamp: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub days_ago: Option<i64>,
    /// The long-term rule these words back, and whether it is still in force.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rule: Option<String>,
    /// Consecutive original text.
    pub excerpt: String,
    /// The message has more text than the excerpt; `line` is where the excerpt starts in the file.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub truncated: bool,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub line: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context: Option<Context>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dates: Vec<DateNote>,
    /// No word matched; the vector fallback found this message by meaning.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub by_meaning: bool,
}

/// The end of the assistant message a very short user message answers, or the start of the user
/// message an assistant message answers.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Context {
    pub block_id: String,
    pub role: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rule: Option<String>,
    pub text: String,
}

fn is_zero(n: &usize) -> bool {
    *n == 0
}

/// New message vectors one search may compute (about six seconds); older sessions wait for
/// `tbrain vector warm` or later searches.
const MAX_NEW_VECTORS: usize = 1000;
/// Messages found by meaning alone that one search may add.
const MAX_ADDED_BY_MEANING: usize = 5;
/// Share of the best keyword score that a message inside the query's time window gains. Fixed
/// before measuring; on LongMemEval it beat ranking the window first (bench/README.md).
const TIME_PRIOR: f64 = 0.5;
/// More time words than this in one query are ignored (and not reported).
const MAX_TIME_WORDS: usize = 6;
/// User messages up to this length ("推吧") are shown with the assistant message they answer.
const SHORT_MESSAGE: usize = 40;
/// Sessions listed as not shown yet.
const MAX_UNEXPANDED: usize = 12;
/// Excerpt length for assistant messages that only fill in a missing query word.
const GAP_EXCERPT: usize = 400;
/// Long messages are matched and shown in pieces of this many characters.
const PIECE: usize = 1_200;
/// Smallest excerpt worth showing, in characters.
const MIN_EXCERPT: usize = 120;

struct Query {
    terms: HashMap<String, usize>,
    phrase: String,
}

impl Query {
    fn new(text: &str) -> Result<Self> {
        let mut found: Vec<(String, usize)> = Vec::new();
        tokenize(text, false, |term, at| found.push((term, at)));
        if found.is_empty() {
            bail!("查询必须包含可检索的文字或数字");
        }
        // A Chinese character that also forms a pair with its neighbour is too common alone.
        let paired: HashSet<usize> = found.iter()
            .filter(|(term, _)| term.chars().count() == 2 && term.chars().all(is_cjk))
            .flat_map(|(term, at)| [*at, at + term.chars().next().map_or(0, char::len_utf8)])
            .collect();
        found.retain(|(term, at)| !(term.starts_with(is_cjk) && term.chars().count() == 1 && paired.contains(at)));
        let mut distinct: Vec<String> = found.into_iter().map(|(term, _)| term).collect::<BTreeSet<_>>().into_iter().collect();
        if distinct.iter().any(|s| !stop_word(s)) {
            distinct.retain(|s| !stop_word(s));
        }
        Ok(Self {
            terms: distinct.into_iter().enumerate().map(|(i, term)| (term, i)).collect(),
            phrase: collapse_whitespace(text).to_lowercase(),
        })
    }
}

/// The query words in one passage.
#[derive(Default)]
struct Terms {
    counts: HashMap<usize, usize>,
    /// (term, character offset), in text order.
    hits: Vec<(usize, usize)>,
    length: usize,
    phrase: bool,
}

impl Terms {
    fn new(text: &str, query: &Query) -> Self {
        let mut out = Self::default();
        let mut at_byte: Vec<(usize, usize)> = Vec::new();
        tokenize(text, true, |term, pos| {
            let id = query.terms.get(&term).copied();
            if id.is_some() || !stop_word(&term) {
                out.length += 1;
            }
            if let Some(id) = id {
                *out.counts.entry(id).or_default() += 1;
                at_byte.push((pos, id));
            }
        });
        if at_byte.is_empty() {
            return out;
        }
        at_byte.sort_unstable();
        let (mut byte, mut chars) = (0, 0);
        for (pos, id) in at_byte {
            chars += text[byte..pos].chars().count();
            byte = pos;
            out.hits.push((id, chars));
        }
        out.phrase = collapse_whitespace(text).to_lowercase().contains(&query.phrase);
        out
    }
}

/// A message, or one consecutive piece of a long one.
struct Passage {
    block: usize,
    range: (usize, usize),
    line: usize,
    terms: Terms,
    /// Query words in the titles of current rules these words back.
    title_terms: HashSet<usize>,
    in_window: bool,
}

struct Session {
    entry: SessionIndexEntry,
    path: String,
    blocks: Vec<MessageBlock>,
    passages: Vec<Passage>,
}

/// Cuts text into consecutive pieces of at most `limit` characters: at line ends when possible,
/// otherwise between words. Yields (byte range, lines before it).
fn pieces(text: &str, limit: usize) -> Vec<((usize, usize), usize)> {
    let (mut out, mut start, mut lines) = (Vec::new(), 0, 0);
    while start < text.len() {
        let rest = &text[start..];
        let mut end = rest.char_indices().nth(limit).map_or(rest.len(), |(byte, _)| byte);
        if end < rest.len() {
            let floor = rest.char_indices().nth(limit * 3 / 4).map_or(0, |(byte, _)| byte);
            let tail = &rest[floor..end];
            let cut = tail.rfind('\n').or_else(|| tail.rfind(|c: char| !c.is_alphanumeric()));
            end = cut.map_or(end, |at| floor + at + tail[at..].chars().next().map_or(0, char::len_utf8));
        }
        out.push(((start, start + end), lines));
        lines += rest[..end].matches('\n').count();
        start += end;
    }
    out
}

/// `end`, or one character later when the cut separates two Chinese characters.
fn word_end(text: &str, end: usize) -> usize {
    let next = text[end..].chars().next().filter(|c| is_cjk(*c));
    next.filter(|_| text[..end].ends_with(is_cjk)).map_or(end, |c| end + c.len_utf8())
}

/// Word statistics over the passages of one speaker.
#[derive(Default)]
struct Stats {
    idf: Vec<f64>,
    average: f64,
}

impl Stats {
    fn new<'a>(passages: impl Iterator<Item = &'a Passage>, terms: usize) -> Self {
        let (mut df, mut count, mut length) = (vec![0usize; terms], 0usize, 0usize);
        for p in passages {
            count += 1;
            length += p.terms.length;
            for &id in p.terms.counts.keys() {
                df[id] += 1;
            }
        }
        let idf = df.into_iter()
            .map(|n| (1.0 + (count as f64 - n as f64 + 0.5) / (n as f64 + 0.5)).ln())
            .collect();
        Self { idf, average: (length as f64 / count.max(1) as f64).max(1.0) }
    }

    /// BM25, plus how many of the query's words are there and whether it holds the whole phrase.
    fn score(&self, p: &Passage) -> f64 {
        let norm = 1.5 * (0.25 + 0.75 * p.terms.length as f64 / self.average);
        let mut ids: Vec<usize> = p.terms.counts.keys().chain(&p.title_terms).copied().collect();
        ids.sort_unstable();
        ids.dedup();
        let bm25: f64 = ids.iter()
            .map(|id| {
                let tf = p.terms.counts.get(id).copied().unwrap_or(1) as f64;
                self.idf[*id] * tf * 2.5 / (tf + norm)
            })
            .sum();
        bm25 + 2.0 * ids.len() as f64 / self.idf.len() as f64 + f64::from(p.terms.phrase)
    }
}

/// Local dates and the query's time windows.
struct Clock {
    tz: Zone,
    today: NaiveDate,
    windows: Vec<Span>,
    /// `--time off` turns off resolved dates and day counts as well.
    annotate: bool,
}

impl Clock {
    fn date_of(&self, timestamp: &str) -> Option<NaiveDate> {
        parse_flexible_timestamp(timestamp).map(|t| temporal::local_date(t, self.tz))
    }

    fn days_ago(&self, date: NaiveDate) -> i64 {
        (self.today - date).num_days()
    }

    /// Said inside a window, or (user messages) tells of an event inside one. Events coarser than
    /// a month ("this year") would match almost any window and are ignored.
    fn in_window(&self, block: &MessageBlock, text: &str) -> bool {
        let Some(said) = self.date_of(&block.timestamp).filter(|_| !self.windows.is_empty()) else {
            return false;
        };
        self.windows.iter().any(|w| w.contains(said))
            || block.role == "user"
                && temporal::mentions(text, said).iter().any(|m| {
                    (m.span.end - m.span.start).num_days() <= 31 && self.windows.iter().any(|w| w.overlaps(&m.span))
                })
    }

    fn note(&self, m: &Mention) -> DateNote {
        DateNote {
            text: m.text.clone(),
            date: m.span.label(),
            approx: m.span.approx,
            days_ago: (m.span.start == m.span.end).then(|| self.days_ago(m.span.start)),
        }
    }

    /// The excerpt's own time words, resolved against the day the message was written.
    fn dates_in(&self, excerpt: &str, timestamp: &str) -> Vec<DateNote> {
        let Some(said) = self.date_of(timestamp).filter(|_| self.annotate) else { return Vec::new() };
        let mut notes: Vec<DateNote> = Vec::new();
        for note in temporal::mentions(excerpt, said).iter().map(|m| self.note(m)) {
            if notes.len() < 4 && !notes.iter().any(|n| (&n.text, &n.date) == (&note.text, &note.date)) {
                notes.push(note);
            }
        }
        notes
    }
}

/// The query with its time words blanked out, or None when nothing searchable would remain.
fn without_time_words(query: &str, found: &[Mention]) -> Option<String> {
    let mut rest = String::with_capacity(query.len());
    let mut at = 0;
    for m in found {
        rest.push_str(&query[at..m.range.0]);
        rest.push(' ');
        at = m.range.1;
    }
    rest.push_str(&query[at..]);
    // Chinese question filler ("我今天做了什么") is not a keyword either.
    const FILLER: &str = "我你他她它们的了吗呢么什啥做干嘛说讲过哪些有是在都那这个一下吧啊时候怎样要会想记得提到聊谈里";
    let mut searchable = rest.chars().any(|c| is_cjk(c) && !FILLER.contains(c));
    tokenize(&rest, false, |term, _| searchable |= !term.chars().any(is_cjk) && !stop_word(&term));
    searchable.then_some(rest)
}

/// What the rules say about one user message, keyed by (session path, block id).
#[derive(Default)]
struct RuleNote {
    label: String,
    /// Title and quote of the current rules it backs.
    current: Vec<(String, String)>,
}

fn rule_notes(meta: &IndexMeta) -> HashMap<(String, String), RuleNote> {
    let mut notes: HashMap<(String, String), RuleNote> = HashMap::new();
    let mut add = |source: &str, label: String| -> Option<(String, String)> {
        let key = parse_source_ref(source)?;
        let note = notes.entry(key.clone()).or_default();
        if !note.label.is_empty() {
            note.label.push('；');
        }
        note.label.push_str(&label);
        Some(key)
    };
    for old in &meta.retired_rules {
        let current = meta.rules.iter().find(|rule| rule.id == old.id);
        if current.is_some_and(|rule| rule.source_ref == old.source_ref) {
            continue; // The same words still back the current version.
        }
        let state = current.map_or("已撤销".to_string(), |rule| format!("已被 v{} 取代", rule.version));
        let day = old.retired_at.get(..10).unwrap_or(&old.retired_at);
        add(&old.source_ref, format!("规则 {} v{} {state}（{day}），不是现行要求", old.id, old.version));
    }
    let mut titles = Vec::new();
    for rule in &meta.rules {
        let scope = rule.worktree.as_deref().map(|w| format!("，仅工作树 {w}")).unwrap_or_default();
        let state = if meta.is_doubtful(&rule.id) { "变更记录有损坏，可能已改" } else { "现行" };
        let label = format!("规则 {} v{} {state}{scope}：{}", rule.id, rule.version, rule.text);
        if let Some(key) = add(&rule.source_ref, label) {
            titles.push((key, (rule.text.clone(), rule.quote.clone().unwrap_or_default())));
        }
    }
    for (key, title) in titles {
        notes.entry(key).or_default().current.push(title);
    }
    notes
}

fn load_sessions(
    store: &ProjectStore,
    entries: Vec<SessionIndexEntry>,
    query: &Query,
    role: &str,
    piece_chars: usize,
    notes: &HashMap<(String, String), RuleNote>,
    clock: &Clock,
) -> Result<Vec<Session>> {
    let mut sessions = Vec::with_capacity(entries.len());
    for entry in entries {
        let path = session_path(&entry);
        let raw = read_file(store, &path)?;
        let (parsed, spans) = parse_session_with_spans(&raw);
        let blocks = parsed.blocks;
        let mut passages = Vec::new();
        for (index, (block, span)) in blocks.iter().zip(&spans).enumerate() {
            if block.role == NOTICE || (role != "all" && role != block.role) {
                continue;
            }
            let first = passages.len();
            let in_window = clock.in_window(block, &block.content);
            for (range, lines) in pieces(&block.content, piece_chars) {
                // Unpunctuated Chinese can only be cut inside a word; that word counts for the first piece.
                let text = &block.content[range.0..word_end(&block.content, range.1)];
                passages.push(Passage {
                    block: index,
                    range,
                    line: span.line + 1 + lines,
                    terms: Terms::new(text, query),
                    title_terms: HashSet::new(),
                    in_window,
                });
            }
            if passages.len() == first {
                continue; // An empty message has nothing to show.
            }
            for (title, quote) in notes.get(&(path.clone(), block.block_id.clone())).iter().flat_map(|n| &n.current) {
                let ids = Terms::new(title, query).counts.into_keys();
                let holds_quote = |p: &Passage| {
                    collapse_whitespace(&block.content[p.range.0..p.range.1]).contains(quote.as_str())
                };
                let at = passages[first..].iter().position(holds_quote).unwrap_or(0) + first;
                passages[at].title_terms.extend(ids);
            }
        }
        sessions.push(Session { entry, path, blocks, passages });
    }
    Ok(sessions)
}

/// One passage that may be shown.
struct Evidence {
    session: usize,
    passage: usize,
    user: bool,
    score: f64,
    at: Option<DateTime<Utc>>,
    terms: Vec<usize>,
    in_window: bool,
    shown: bool,
}

/// Everything needed to turn a passage into what the reader sees.
struct View<'a> {
    sessions: &'a [Session],
    notes: &'a HashMap<(String, String), RuleNote>,
    clock: &'a Clock,
    role: &'a str,
    user: Stats,
    assistant: Stats,
}

impl View<'_> {
    fn window(&self, session: usize, passage: usize, cap: usize) -> SearchWindow {
        let s = &self.sessions[session];
        let p = &s.passages[passage];
        let block = &s.blocks[p.block];
        let stats = if block.role == "user" { &self.user } else { &self.assistant };
        let text = &block.content[p.range.0..word_end(&block.content, p.range.1)];
        let start = excerpt_start(text, &p.terms.hits, &stats.idf, cap);
        let from = text.char_indices().nth(start).map_or(text.len(), |(b, _)| b);
        let excerpt: String = text[from..].chars().take(cap).collect();
        let truncated = excerpt.len() < block.content.len();
        SearchWindow {
            block_id: block.block_id.clone(),
            role: block.role.clone(),
            timestamp: block.timestamp.clone(),
            days_ago: self.clock.date_of(&block.timestamp).filter(|_| self.clock.annotate).map(|d| self.clock.days_ago(d)),
            rule: self.rule_label(s, block),
            line: if truncated { p.line + text[..from].matches('\n').count() } else { 0 },
            truncated,
            context: self.context(s, p.block),
            dates: self.clock.dates_in(&excerpt, &block.timestamp),
            excerpt,
            by_meaning: false,
        }
    }

    fn rule_label(&self, s: &Session, block: &MessageBlock) -> Option<String> {
        self.notes.get(&(s.path.clone(), block.block_id.clone())).map(|n| n.label.clone())
    }

    fn context(&self, s: &Session, block: usize) -> Option<Context> {
        let own = &s.blocks[block];
        let user = own.role == "user";
        if self.role != "all" || (user && own.content.trim().chars().count() > SHORT_MESSAGE) {
            return None;
        }
        let before = s.blocks[..block].iter().rev().find(|b| b.role != NOTICE)
            .filter(|b| (b.role == "user") != user)?;
        let text = collapse_whitespace(&before.content);
        let n = text.chars().count();
        // An answer picks up where the assistant stopped; a reply is about how the user began.
        let text = if user {
            text.chars().skip(n.saturating_sub(160)).collect()
        } else {
            text.chars().take(80).collect()
        };
        Some(Context { block_id: before.block_id.clone(), role: before.role.clone(), rule: self.rule_label(s, before), text })
    }

    fn header(&self, session: usize) -> SearchHit {
        let s = &self.sessions[session];
        SearchHit {
            session_id: s.entry.session_id.clone(),
            title: s.entry.title.clone(),
            date: s.entry.date.clone(),
            path: s.path.clone(),
            windows: Vec::new(),
        }
    }
}

/// Where a `cap`-character excerpt starts so that it holds the best group of query words.
fn excerpt_start(text: &str, hits: &[(usize, usize)], idf: &[f64], cap: usize) -> usize {
    let total = text.chars().count();
    if total <= cap || hits.is_empty() {
        return 0;
    }
    // Slides over the matches; both edges only move forward.
    let (mut best, mut from, mut to) = ((f64::NEG_INFINITY, 0), 0, 0);
    let mut inside = vec![0usize; idf.len()];
    for &(_, at) in hits {
        let start = at.saturating_sub(cap / 2).min(total - cap);
        while to < hits.len() && hits[to].1 < start + cap {
            inside[hits[to].0] += 1;
            to += 1;
        }
        while hits[from].1 < start {
            inside[hits[from].0] -= 1;
            from += 1;
        }
        // A different word counts far more than the same word again.
        let value: f64 = inside.iter().zip(idf).filter(|(n, _)| **n > 0)
            .map(|(n, idf)| idf.max(0.05) * (1.0 + 0.08 * (*n - 1) as f64))
            .sum();
        if value > best.0 {
            best = (value, start);
        }
    }
    best.1
}

fn json_len(value: &impl Serialize) -> usize {
    serde_json::to_vec(value).map_or(0, |json| json.len() + 1)
}

/// One page being filled: sessions in the order they came up, each with its messages.
struct Page<'a> {
    view: &'a View<'a>,
    left: usize,
    hits: Vec<(usize, SearchHit)>,
}

impl Page<'_> {
    fn windows_of(&self, session: usize) -> usize {
        self.hits.iter().find(|(s, _)| *s == session).map_or(0, |(_, hit)| hit.windows.len())
    }

    /// Adds the message with at most `cap` characters, shortening it further when little space is
    /// left. Returns false, adding nothing, when not even a short excerpt fits.
    fn add(&mut self, session: usize, passage: usize, cap: usize, by_meaning: bool) -> bool {
        let known = self.hits.iter().position(|(s, _)| *s == session);
        let header = if known.is_some() { 0 } else { json_len(&self.view.header(session)) };
        let mut cap = cap;
        let window = loop {
            let mut w = self.view.window(session, passage, cap);
            w.by_meaning = by_meaning;
            let cost = json_len(&w) + header;
            if cost <= self.left {
                self.left -= cost;
                break w;
            }
            let chars = w.excerpt.chars().count();
            if chars <= MIN_EXCERPT {
                return false;
            }
            let bytes_per_char = (json_len(&w.excerpt) as f64 / chars as f64).max(1.0);
            let over = ((cost - self.left) as f64 / bytes_per_char).ceil() as usize;
            cap = chars.saturating_sub(over.max(8)).max(MIN_EXCERPT);
        };
        let slot = known.unwrap_or_else(|| {
            self.hits.push((session, self.view.header(session)));
            self.hits.len() - 1
        });
        self.hits[slot].1.windows.push(window);
        true
    }

    /// The largest excerpt length with which all of `items` fit into `budget`: short messages stay
    /// whole and long ones shrink together.
    fn shared_cap(&self, items: &[(usize, usize)], budget: usize, max: usize) -> usize {
        let costs: Vec<(usize, usize, f64)> = items.iter()
            .map(|&(s, p)| {
                let w = self.view.window(s, p, max);
                let (chars, text) = (w.excerpt.chars().count(), json_len(&w.excerpt));
                (json_len(&w) - text + json_len(&self.view.header(s)), chars, text as f64 / chars.max(1) as f64)
            })
            .collect();
        let total = |cap: usize| -> usize {
            costs.iter().map(|(fixed, chars, per)| fixed + ((*chars).min(cap) as f64 * per) as usize).sum()
        };
        let (mut low, mut high) = (MIN_EXCERPT.min(max), max);
        while low < high {
            let mid = (low + high).div_ceil(2);
            if total(mid) <= budget { low = mid } else { high = mid - 1 }
        }
        low
    }
}

/// docs/SEARCH.md "一页放什么". Marks what it shows; calling it again gives the next page.
fn fill_page(page: &mut Page, pool: &mut [Evidence], seen: &HashSet<usize>, limit: usize, per_session: usize, snippet: usize) {
    let by_rank = |a: &Evidence, b: &Evidence| b.score.total_cmp(&a.score).then(b.at.cmp(&a.at)).then(a.passage.cmp(&b.passage));
    let mut order: Vec<usize> = (0..pool.len()).filter(|&i| !pool[i].shown).collect();
    order.sort_by(|&a, &b| by_rank(&pool[a], &pool[b]));

    // 1. The best user message of each session, sessions not shown on earlier pages first.
    let mut met = HashSet::new();
    let mut firsts: Vec<usize> = order.iter().copied()
        .filter(|&i| pool[i].user && met.insert(pool[i].session))
        .collect();
    firsts.sort_by_key(|&i| seen.contains(&pool[i].session));
    if firsts.len() > limit && limit > 1 && !pool[firsts[limit - 1]].in_window {
        // The last place belongs to the newest word on the subject when none of the others is newer.
        let newest = firsts[..limit].iter().filter_map(|&i| pool[i].at).max();
        let strong = |i: usize| {
            pool[i].terms.len() >= 2 || pool[i].terms.iter().any(|&t| page.view.user.idf[t] >= 1.0)
        };
        let later = firsts[limit..].iter().copied()
            .filter(|&i| strong(i) && pool[i].at > newest && !seen.contains(&pool[i].session))
            .max_by_key(|&i| pool[i].at);
        if let Some(i) = later {
            firsts.truncate(limit - 1);
            firsts.push(i);
        }
    }
    firsts.truncate(limit);
    let others = order.iter().any(|&i| !pool[i].user);
    let share = if others { page.left * 2 / 3 } else { page.left };
    let items: Vec<_> = firsts.iter().map(|&i| (pool[i].session, pool[i].passage)).collect();
    let cap = page.shared_cap(&items, share, snippet);
    for i in firsts {
        pool[i].shown = page.add(pool[i].session, pool[i].passage, cap, false);
    }

    // 2. Query words only the assistant ever used: file names, numbers, error texts.
    let user_terms: HashSet<usize> = pool.iter().filter(|e| e.user).flat_map(|e| e.terms.iter().copied()).collect();
    let mut covered = user_terms;
    for &i in &order {
        if !pool[i].user && pool[i].terms.iter().any(|t| !covered.contains(t)) {
            if !page.add(pool[i].session, pool[i].passage, snippet.min(GAP_EXCERPT), false) {
                break;
            }
            pool[i].shown = true;
            covered.extend(pool[i].terms.iter().copied());
        }
    }

    // 3. More of the user's words, then 4. more of the assistant's.
    for user in [true, false] {
        for &i in &order {
            let e = &pool[i];
            let on_page = page.windows_of(e.session);
            if e.shown || e.user != user || on_page >= per_session || (on_page == 0 && page.hits.len() >= limit) {
                continue;
            }
            if !page.add(e.session, e.passage, snippet, false) {
                return;
            }
            pool[i].shown = true;
        }
    }
}

/// Embeds every message of a project ahead of time so the first fallback does not wait.
/// Returns (messages, newly embedded).
pub fn warm_vectors(store: &ProjectStore, embedder: &EmbedderRef) -> Result<(usize, usize)> {
    let mut contents = Vec::new();
    for entry in &store.load_index_meta()?.sessions {
        let raw = read_file(store, &session_path(entry))?;
        contents.extend(parse_session_markdown(&raw)?.blocks.into_iter().filter(|b| b.role != NOTICE).map(|b| b.content));
    }
    let mut cache = VectorCache::load(VectorCache::path_for(&store.project_id, embedder.0.model()));
    let before = cache.len();
    let texts: Vec<&str> = contents.iter().map(String::as_str).collect();
    cache.warm_entries(embedder.0.as_ref(), &texts)?;
    let added = cache.len() - before;
    cache.save()?;
    Ok((contents.len(), added))
}

/// docs/VECTOR.md: the message closest in meaning from each of the closest sessions, leaving out
/// those `found` by words, which have their own place in the pages. A failure is
/// reported in the note and changes nothing else.
fn by_meaning(store: &ProjectStore, request: &SearchRequest, reason: &str, sessions: &[Session], found: &HashSet<(usize, usize)>) -> (VectorNote, Vec<(usize, usize)>) {
    let mut note = VectorNote { reason: reason.into(), used: false, model: None, added: 0, uncomputed: 0, note: None };
    let embedder = match request.embedder.clone().map_or_else(vector::system_embedder, Ok) {
        Ok(e) => e,
        Err(why) => {
            note.note = Some(why);
            return (note, Vec::new());
        }
    };
    note.model = Some(embedder.0.model().to_string());
    // Newest first, so a capped first run covers recent work.
    let mut order: Vec<usize> = (0..sessions.len()).collect();
    order.sort_by_key(|&s| std::cmp::Reverse(sessions[s].entry.event_time()));
    let mut places = Vec::new();
    for s in order {
        let mut last = None;
        for (p, passage) in sessions[s].passages.iter().enumerate() {
            if last.replace(passage.block) != Some(passage.block) && !found.contains(&(s, passage.block)) {
                places.push((s, p));
            }
        }
    }
    let texts: Vec<&str> = places.iter()
        .map(|&(s, p)| sessions[s].blocks[sessions[s].passages[p].block].content.as_str())
        .collect();
    let mut cache = VectorCache::load(VectorCache::path_for(&store.project_id, embedder.0.model()));
    let lookup = match cache.vectors(embedder.0.as_ref(), &texts, Some(&request.query), MAX_NEW_VECTORS) {
        Ok(lookup) => lookup,
        Err(err) => {
            note.note = Some(format!("向量计算失败：{err:#}"));
            return (note, Vec::new());
        }
    };
    if let Err(err) = cache.save() {
        note.note = Some(format!("向量缓存未能保存：{err:#}"));
    }
    if lookup.skipped > 0 {
        note.uncomputed = lookup.skipped;
        note.note = Some(format!("本次只为最近的消息计算了向量，另有 {} 条未计算；可运行 `tbrain vector warm`", lookup.skipped));
    }
    let query = lookup.query.expect("query embedded");
    let mut close: Vec<(f32, (usize, usize))> = lookup.vectors.iter().zip(places)
        .filter_map(|(v, place)| Some((vector::dot(&query, v.as_ref()?), place)))
        .filter(|(similarity, _)| similarity.is_finite())
        .collect();
    close.sort_by(|a, b| b.0.total_cmp(&a.0).then(a.1.cmp(&b.1)));
    let mut met = HashSet::new();
    close.retain(|(_, (s, _))| met.insert(*s));
    close.truncate(MAX_ADDED_BY_MEANING);
    note.used = true;
    (note, close.into_iter().map(|(_, place)| place).collect())
}

pub fn search_memory(store: &ProjectStore, request: &SearchRequest) -> Result<SearchResult> {
    validate_role(&request.role)?;
    for (name, value, allowed) in [
        ("mode", &request.mode, ["any", "all"]),
        ("time", &request.time, ["auto", "off"]),
        ("vector", &request.vector, ["auto", "off"]),
    ] {
        if !allowed.contains(&value.as_str()) {
            bail!("无效的检索 {name}: {value}");
        }
    }
    let (now, tz) = request.clock.unwrap_or_else(|| (temporal::now(), temporal::zone()));
    let today = temporal::local_date(now, tz);
    let time_words = if request.time == "auto" { temporal::mentions(&request.query, today) } else { Vec::new() };
    let lexical = without_time_words(&request.query, &time_words);
    // Nothing but time words ("what did I do last week"): list that time by date.
    let time_only = !time_words.is_empty() && lexical.is_none();
    let words = lexical.as_deref().unwrap_or(&request.query);
    let clock = Clock {
        tz,
        today,
        windows: time_words.iter().take(MAX_TIME_WORDS).map(|m| m.span.widened()).collect(),
        annotate: request.time == "auto",
    };
    let query = Query::new(words)?;
    let term_count = query.terms.len();
    let strict = request.mode == "all" && !time_only;
    let range = date_range(request.since.as_deref(), request.until.as_deref())?;
    let limit = request.limit.clamp(1, 50);
    let snippet = request.snippet_chars.clamp(1, 60_000);
    let per_session = request.max_windows.clamp(1, 20);

    let mut meta = store.load_index_meta()?;
    let notes = rule_notes(&meta);
    let entries: Vec<_> = std::mem::take(&mut meta.sessions).into_iter().filter(|s| in_range(s, range)).collect();
    let sessions = load_sessions(store, entries, &query, &request.role, snippet.max(PIECE), &notes, &clock)?;
    let of = |user: bool| {
        let speaker = sessions.iter().flat_map(move |s| {
            s.passages.iter().filter(move |p| (s.blocks[p.block].role == "user") == user)
        });
        Stats::new(speaker, term_count)
    };
    let view = View { sessions: &sessions, notes: &notes, clock: &clock, role: &request.role, user: of(true), assistant: of(false) };

    // Everything that matches the words.
    let evidence = |session: usize, passage: usize, score: f64, terms: Vec<usize>| {
        let s = &sessions[session];
        let block = &s.blocks[s.passages[passage].block];
        Evidence {
            session,
            passage,
            user: block.role == "user",
            score,
            at: parse_flexible_timestamp(&block.timestamp).or_else(|| s.entry.event_time()),
            terms,
            in_window: s.passages[passage].in_window,
            shown: false,
        }
    };
    let mut pool = Vec::new();
    for (s, session) in sessions.iter().enumerate().filter(|_| !time_only) {
        for (p, passage) in session.passages.iter().enumerate() {
            let terms: BTreeSet<usize> = passage.terms.counts.keys().chain(&passage.title_terms).copied().collect();
            if !terms.is_empty() {
                let stats = if session.blocks[passage.block].role == "user" { &view.user } else { &view.assistant };
                pool.push(evidence(s, p, stats.score(passage), terms.into_iter().collect()));
            }
        }
    }
    let message = |e: &Evidence| (e.session, sessions[e.session].passages[e.passage].block);
    let found = |pool: &[Evidence], user: bool| {
        pool.iter().filter(|e| e.user == user && !e.terms.is_empty())
            .map(message).collect::<HashSet<_>>()
    };
    let top = |user: bool| pool.iter().filter(|e| e.user == user).map(|e| e.score).fold(0.0, f64::max);
    let (top_user, top_assistant) = (top(true), top(false));
    // Time is a prior, not a filter (docs/TIMELINE.md).
    for e in pool.iter_mut().filter(|e| e.in_window) {
        e.score += TIME_PRIOR * if e.user { top_user } else { top_assistant };
    }

    // `--mode all`: the session holds every word. When none does, the closest ones are offered apart.
    let mut partial = false;
    if strict {
        let mut held: HashMap<usize, HashSet<usize>> = HashMap::new();
        for e in &pool {
            held.entry(e.session).or_default().extend(&e.terms);
        }
        partial = !pool.is_empty() && !held.values().any(|t| t.len() == term_count);
        if !partial {
            pool.retain(|e| held[&e.session].len() == term_count);
        }
    }

    // Vectors only when the words of the query find nothing.
    let text_sessions: HashSet<usize> = pool.iter().map(|e| e.session).collect();
    let chinese: Vec<&usize> = query.terms.iter().filter(|(t, _)| t.chars().count() > 1 && t.chars().all(is_cjk)).map(|(_, id)| id).collect();
    let absent = |id: &usize| !pool.iter().any(|e| e.terms.contains(id));
    let reason = if request.vector != "auto" || time_only || strict {
        None
    } else if pool.is_empty() {
        Some("no_match")
    } else if !chinese.is_empty() && chinese.into_iter().all(absent) {
        Some("cross_language")
    } else {
        None
    };
    let (mut vector, meaning) = match reason {
        Some(reason) => {
            let (note, places) = by_meaning(store, request, reason, &sessions, &pool.iter().map(message).collect());
            (Some(note), places)
        }
        None => (None, Vec::new()),
    };

    // Sessions of that time without any of the words: listed when they fit on one page; a wide
    // window ("last year") would bury the rest. A query of only time words lists all user messages.
    let mut by_time = Vec::new();
    for (s, session) in sessions.iter().enumerate().filter(|(s, _)| !strict && !text_sessions.contains(s)) {
        let is_user = |p: &Passage| session.blocks[p.block].role == "user";
        let inside: Vec<usize> = (0..session.passages.len()).filter(|&p| session.passages[p].in_window).collect();
        let mut own: Vec<usize> = inside.iter().copied().filter(|&p| is_user(&session.passages[p])).collect();
        if own.is_empty() {
            own = inside.into_iter().take(1).collect();
        }
        own.truncate(if time_only { usize::MAX } else { 1 });
        by_time.extend(own.into_iter().map(|p| evidence(s, p, TIME_PRIOR * top_user, Vec::new())));
    }
    let time_sessions = by_time.iter().map(|e| e.session).collect::<HashSet<_>>().len();
    let listed_by_time_only = if time_only || time_sessions <= limit { time_sessions } else { 0 };
    if listed_by_time_only > 0 {
        pool.extend(by_time);
    }
    let time_window = (!time_words.is_empty()).then(|| TimeWindow {
        today: today.to_string(),
        mentions: time_words.iter().take(MAX_TIME_WORDS).map(|m| clock.note(m)).collect(),
        searched: clock.windows.iter().map(Span::label).collect(),
        sessions_in_window: pool.iter().filter(|e| !e.terms.is_empty() && e.in_window).map(|e| e.session).collect::<HashSet<_>>().len(),
        listed_by_time_only,
    });

    // Fill pages up to the requested one; what earlier pages showed is skipped.
    let matching: HashSet<usize> = pool.iter().map(|e| e.session).collect();
    let budget = SEARCH_JSON_BUDGET.max(if snippet > 1_500 { snippet + 2_000 } else { 0 });
    // Reserve space for a preview, not a second page of titles at the expense of the evidence.
    let waiting = matching.len().saturating_sub(limit).min(3);
    let envelope = 420 + 170 * waiting + time_window.as_ref().map_or(0, json_len) + vector.as_ref().map_or(0, json_len);
    let page_number = request.page.max(1);
    let limit = if partial { limit.min(5) } else { limit };
    let mut seen: HashSet<usize> = HashSet::new();
    let mut hits = Vec::new();
    for number in 1..=page_number {
        let mut page = Page { view: &view, left: budget.saturating_sub(envelope), hits: Vec::new() };
        // Found by meaning: a small share kept aside, shown after everything found by words.
        let spare = if number > 1 || meaning.is_empty() { 0 } else if pool.is_empty() { page.left } else { page.left / 4 };
        page.left -= spare;
        fill_page(&mut page, &mut pool, &seen, limit, per_session, snippet);
        if spare > 0 {
            page.left += spare;
            let fresh: Vec<_> = meaning.iter().copied()
                .filter(|&(s, p)| !pool.iter().any(|e| message(e) == (s, sessions[s].passages[p].block)))
                .collect();
            let cap = page.shared_cap(&fresh, page.left, snippet);
            for (s, p) in fresh {
                if page.add(s, p, cap, true) {
                    vector.as_mut().expect("noted").added += 1;
                }
            }
        }
        seen.extend(page.hits.iter().map(|(s, _)| *s));
        // The rest of a long message is one `read --around-block` away, not another page.
        let done: HashSet<_> = pool.iter().filter(|e| e.shown).map(message).collect();
        pool.iter_mut().filter(|e| done.contains(&message(e))).for_each(|e| e.shown = true);
        hits = page.hits.into_iter().map(|(_, hit)| hit).collect();
        if hits.is_empty() {
            break;
        }
    }

    let count = |user: bool| {
        let all = found(&pool, user);
        let done: HashSet<_> = pool.iter().filter(|e| e.shown && e.user == user && !e.terms.is_empty())
            .map(message).collect();
        Count { matched: all.len(), shown: done.len() }
    };
    let (user_messages, assistant_messages) = (count(true), count(false));
    let has_more = !partial && pool.iter().any(|e| !e.shown);
    let unexpanded_sessions = unexpanded(&pool, &seen, &sessions, &query, words);
    let coverage_summary = coverage(&pool, user_messages, assistant_messages, request, page_number, has_more, partial, time_only, term_count);
    let (hits, partial_hits) = if partial { (Vec::new(), hits) } else { (hits, Vec::new()) };
    let mut result = SearchResult {
        coverage_summary,
        page: page_number,
        has_more,
        user_messages: if partial { Count::default() } else { user_messages },
        assistant_messages: if partial { Count::default() } else { assistant_messages },
        total_sessions_scanned: sessions.len(),
        total_matching_sessions: if partial { 0 } else { matching.len() },
        match_mode: if partial { "partial_fallback" } else { "exact" }.into(),
        hits,
        partial_hits,
        unexpanded_sessions: if partial { Vec::new() } else { unexpanded_sessions },
        time_window,
        vector,
    };
    while json_len(&result) > budget && result.unexpanded_sessions.pop().is_some() {}
    Ok(result)
}

/// Matching sessions no page has shown yet, best first.
fn unexpanded(pool: &[Evidence], seen: &HashSet<usize>, sessions: &[Session], query: &Query, words: &str) -> Vec<UnexpandedSession> {
    // Query words as the reader typed them.
    let mut typed = vec![String::new(); query.terms.len()];
    tokenize(words, false, |term, pos| {
        if let Some(&id) = query.terms.get(&term) {
            if typed[id].is_empty() {
                let rest = words[pos..].chars();
                typed[id] = if term.starts_with(is_cjk) {
                    rest.take(term.chars().count()).collect()
                } else {
                    rest.take_while(char::is_ascii_alphanumeric).take(24).collect()
                };
            }
        }
    });
    let mut best: HashMap<usize, (f64, BTreeSet<usize>)> = HashMap::new();
    for e in pool.iter().filter(|e| !seen.contains(&e.session)) {
        let row = best.entry(e.session).or_insert((f64::NEG_INFINITY, BTreeSet::new()));
        // Sessions the user spoke in come up first, as they do on the next page.
        row.0 = row.0.max(if e.user { e.score + 1e6 } else { e.score });
        row.1.extend(&e.terms);
    }
    let mut rows: Vec<_> = best.into_iter().collect();
    rows.sort_by(|(a, x), (b, y)| {
        y.0.total_cmp(&x.0).then(sessions[*b].entry.event_time().cmp(&sessions[*a].entry.event_time())).then(a.cmp(b))
    });
    rows.into_iter().take(MAX_UNEXPANDED)
        .map(|(s, (_, terms))| UnexpandedSession {
            session_id: sessions[s].entry.session_id.clone(),
            date: sessions[s].entry.date.clone(),
            title: sessions[s].entry.title.chars().take(32).collect(),
            matched_terms: terms.into_iter().take(3).map(|t| typed[t].clone()).collect(),
        })
        .collect()
}

/// One honest sentence on what was found, what was shown and what is left.
#[allow(clippy::too_many_arguments)]
fn coverage(
    pool: &[Evidence], user: Count, assistant: Count, request: &SearchRequest,
    page: usize, has_more: bool, partial: bool, time_only: bool, term_count: usize,
) -> String {
    if partial {
        return "没有一场会话含有全部查询词；下面是最接近的几场（partial_hits）。".into();
    }
    if pool.is_empty() {
        return "没有消息含有这些词。换个说法，或用记忆原文的语言再搜。".into();
    }
    let mut out = if time_only {
        let shown = pool.iter().filter(|e| e.shown).count();
        format!("那段时间有 {} 条消息，已显示 {shown} 条。", pool.len())
    } else {
        let mut parts = Vec::new();
        if request.role != "assistant" {
            parts.push(format!("你的原话命中 {} 条，已显示 {} 条", user.matched, user.shown));
        }
        if request.role != "user" {
            parts.push(format!("助手回复命中 {} 条，已显示 {} 条", assistant.matched, assistant.shown));
        }
        parts.join("；") + "。"
    };
    if has_more {
        out.push_str(&format!("未显示的加 --page {} 继续看", page + 1));
        let best = pool.iter().filter(|e| !e.shown).map(|e| e.terms.len()).max().unwrap_or(0);
        if best > 0 {
            out.push_str(&format!("，其中匹配最好的一条含 {best}/{term_count} 个查询词"));
        }
        out.push('。');
    }
    out
}

/// The result as text for an agent to read; the same content as the JSON.
pub fn render_text(result: &SearchResult) -> String {
    let mut out = format!("{}\n", result.coverage_summary);
    if let Some(time) = &result.time_window {
        let read: Vec<_> = time.mentions.iter().map(|m| format!("“{}”= {}", m.text, m.date)).collect();
        out.push_str(&format!("时间：今天 {}，{}\n", time.today, read.join("；")));
    }
    if let Some(v) = &result.vector {
        let what = if v.used { format!("另按意思找到 {} 条（标 [按意思]，不含查询词）", v.added) } else { "没有按意思补充".into() };
        out.push_str(&format!("{what}{}\n", v.note.as_deref().map(|n| format!("：{n}")).unwrap_or_default()));
    }
    let speaker = |role: &str| if role == "user" { "[USER]" } else { "[ASSISTANT]" };
    for hit in result.hits.iter().chain(&result.partial_hits) {
        out.push_str(&format!("\n## {} {}\n{}\n", hit.date, hit.title, hit.path));
        for w in &hit.windows {
            let ago = match w.days_ago {
                Some(0) => "（今天）".to_string(),
                Some(n) if n > 0 => format!("（{n} 天前）"),
                _ => String::new(),
            };
            let time = w.timestamp.get(..16).unwrap_or(&w.timestamp).replace('T', " ");
            let tag = if w.by_meaning { " [按意思]" } else { "" };
            let rule = w.rule.as_deref().map(|r| format!(" [{r}]")).unwrap_or_default();
            out.push_str(&format!("\n{} {} {time}{ago}{tag}{rule}\n", speaker(&w.role), w.block_id));
            if let Some(c) = &w.context {
                let rule = c.rule.as_deref().map(|r| format!(" [{r}]")).unwrap_or_default();
                out.push_str(&format!("（前一条 {} {}{rule}：{}）\n", speaker(&c.role), c.block_id, c.text));
            }
            out.push_str(w.excerpt.trim_end());
            out.push('\n');
            if w.truncated {
                out.push_str(&format!("（节选，全文 --around-block {}）\n", w.block_id));
            }
            if !w.dates.is_empty() {
                let dates: Vec<_> = w.dates.iter().map(|d| format!("“{}”= {}", d.text, d.date)).collect();
                out.push_str(&format!("（日期：{}）\n", dates.join("；")));
            }
        }
    }
    if !result.unexpanded_sessions.is_empty() {
        out.push_str("\n还没显示的会话：\n");
        for s in &result.unexpanded_sessions {
            out.push_str(&format!("- {} {} {}\n", s.date, s.session_id, s.title));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chinese_words_are_pairs_and_a_lone_character_still_counts() {
        let terms = |q: &str| {
            let mut t: Vec<_> = Query::new(q).unwrap().terms.into_keys().collect();
            t.sort();
            t
        };
        assert_eq!(terms("推送阈值"), ["推送", "送阈", "阈值"]);
        assert_eq!(terms("改 port 的 bug"), ["bug", "port", "改", "的"]);
        assert_eq!(terms("the login"), ["login"]);
        assert_eq!(terms("the"), ["the"]);
        assert!(Query::new(" ！").is_err());
    }

    #[test]
    fn long_messages_split_into_consecutive_pieces() {
        let text = format!("{}\n{}\n短句\n", "甲".repeat(30), "乙".repeat(95));
        let cut = pieces(&text, 40);
        assert_eq!(cut.first().unwrap().0 .0, 0);
        assert_eq!(cut.last().unwrap().0 .1, text.len());
        for pair in cut.windows(2) {
            assert_eq!(pair[0].0 .1, pair[1].0 .0);
        }
        assert!(cut.iter().all(|((a, b), _)| text[*a..*b].chars().count() <= 40), "{cut:?}");
        assert_eq!((cut[0].1, cut[1].1), (0, 1));
        assert_eq!(pieces("短", 40), [((0, 3), 0)]);
    }
}
