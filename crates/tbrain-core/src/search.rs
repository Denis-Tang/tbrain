//! docs/SEARCH.md: finding the user's words, the unit being a message. No model is called except
//! the optional local embedder of docs/VECTOR.md, and only when words find nothing.
use crate::origin::NOTICE;
use crate::r1_hooks::{CandidateExt, NoopTrackHook, SearchTrackConfig, SearchTrackHook, SegIdxMode};
use crate::read::{date_range, in_range, read_file, session_path, validate_role};
use crate::segidx::{
    bm25_idf, file_stat, load_valid_rules_snapshot, naive_date_to_day, non_code_text, CorpusStats,
    ScoringMode, SegIdxEngine,
};
use crate::storage::{
    collapse_whitespace, parse_flexible_timestamp, parse_session_with_spans_light, parse_source_ref,
    IndexMeta, MessageBlock, ProjectStore, SessionIndexEntry,
};
use crate::temporal::{self, Mention, Span, Zone};
use crate::text::{is_cjk, stop_word, tokenize};
use crate::vector::{self, EmbedderRef, VectorCache};
use anyhow::{bail, Result};
use chrono::{DateTime, NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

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

/// Unified corpus-wide word statistics across all speakers (`BUG-3`: speaker-role authority
/// stays separate from IDF/avgdl, and rule `title_terms` are counted in `df`).
#[derive(Default)]
struct Stats {
    idf: Vec<f64>,
    average: f64,
}

impl Stats {
    fn new_unified<'a>(passages: impl Iterator<Item = &'a Passage>, terms: usize) -> Self {
        let (mut df, mut count, mut length) = (vec![0usize; terms], 0usize, 0usize);
        let mut seen_ids: Vec<usize> = Vec::new();
        for p in passages {
            count += 1;
            length += p.terms.length;
            seen_ids.clear();
            seen_ids.extend(p.terms.counts.keys().copied());
            seen_ids.extend(p.title_terms.iter().copied());
            seen_ids.sort_unstable();
            seen_ids.dedup();
            for &id in &seen_ids {
                df[id] += 1;
            }
        }
        let idf = df
            .into_iter()
            .map(|n| (1.0 + (count as f64 - n as f64 + 0.5) / (n as f64 + 0.5)).ln())
            .collect();
        Self {
            idf,
            average: (length as f64 / count.max(1) as f64).max(1.0),
        }
    }

    /// Construct corpus-wide unified `Stats` directly from `segidx` global DF + average length.
    fn from_segidx(corpus: CorpusStats, global_df: &[u64], title_df: &[u64]) -> Self {
        let n = corpus.live_docs.max(1);
        let idf = global_df
            .iter()
            .zip(title_df)
            .map(|(&df, &tdf)| bm25_idf(n, df.saturating_add(tdf).min(n)))
            .collect();
        Self {
            idf,
            average: corpus.avgdl_total().max(1.0),
        }
    }

    /// BM25, plus how many of the query's words are there and whether it holds the whole phrase.
    fn score(&self, p: &Passage) -> f64 {
        let norm = 1.5 * (0.25 + 0.75 * p.terms.length as f64 / self.average);
        let mut ids: Vec<usize> = p.terms.counts.keys().chain(&p.title_terms).copied().collect();
        ids.sort_unstable();
        ids.dedup();
        let bm25: f64 = ids
            .iter()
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

    /// Whether the message itself was spoken inside a query time window (O(1), zero regex).
    fn said_in_window(&self, block: &MessageBlock) -> Option<(NaiveDate, bool)> {
        if self.windows.is_empty() {
            return None;
        }
        let said = self.date_of(&block.timestamp)?;
        let inside = self.windows.iter().any(|w| w.contains(said));
        Some((said, inside))
    }

    /// Passage-local `TimeMatch` (`BUG-1`): checks ONLY this passage's prose/quoted spans
    /// (never bleeding across a 64 KiB block or scanning fenced logs/code).
    fn passage_in_window(&self, block: &MessageBlock, said_info: Option<(NaiveDate, bool)>, passage_text: &str) -> bool {
        let Some((said, said_inside)) = said_info else {
            return false;
        };
        if said_inside {
            return true;
        }
        if block.role != "user" {
            return false;
        }
        let prose = non_code_text(passage_text);
        temporal::mentions(&prose, said).iter().any(|m| {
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

#[allow(clippy::too_many_arguments)]
fn load_sessions(
    store: &ProjectStore,
    entries: Vec<SessionIndexEntry>,
    query: &Query,
    role: &str,
    piece_chars: usize,
    notes: &HashMap<(String, String), RuleNote>,
    clock: &Clock,
    time_only: bool,
    strict: bool,
    limit: usize,
) -> Result<Vec<Session>> {
    let mut sessions = Vec::with_capacity(entries.len());
    let mut time_only_non_lexical_sessions = 0usize;
    for entry in entries {
        let path = session_path(&entry);
        let raw = read_file(store, &path)?;
        let (parsed, spans) = parse_session_with_spans_light(&raw);
        let blocks = parsed.blocks;
        let mut passages = Vec::new();
        let mut session_has_lexical = false;
        let mut session_has_in_window_user = false;
        // Skip scanning non-lexical sessions for `by_time` when strict mode ignores them or
        // more than `limit` non-lexical in-window sessions are already known (`listed_by_time_only == 0`).
        let need_non_lexical_window =
            time_only || (!strict && time_only_non_lexical_sessions <= limit);
        for (index, (block, span)) in blocks.iter().zip(&spans).enumerate() {
            if block.role == NOTICE || (role != "all" && role != block.role) {
                continue;
            }
            let first = passages.len();
            let said_info = clock.said_in_window(block);
            let rule_titles = notes.get(&(path.clone(), block.block_id.clone()));
            let mut block_title_ids: Vec<(Vec<usize>, &str)> = Vec::new();
            if let Some(note) = rule_titles {
                for (title, quote) in &note.current {
                    let ids: Vec<usize> = Terms::new(title, query).counts.into_keys().collect();
                    if !ids.is_empty() {
                        block_title_ids.push((ids, quote.as_str()));
                    }
                }
            }
            for (range, lines) in pieces(&block.content, piece_chars) {
                // Unpunctuated Chinese can only be cut inside a word; that word counts for the first piece.
                let text = &block.content[range.0..word_end(&block.content, range.1)];
                let terms = if time_only {
                    Terms::default()
                } else {
                    Terms::new(text, query)
                };
                if !terms.counts.is_empty() {
                    session_has_lexical = true;
                }
                let need_check = !clock.windows.is_empty()
                    && (!terms.counts.is_empty()
                        || !block_title_ids.is_empty()
                        || said_info.is_some_and(|(_, inside)| inside)
                        || (need_non_lexical_window && (time_only || !session_has_in_window_user)));
                let in_window = if need_check {
                    clock.passage_in_window(block, said_info, text)
                } else {
                    false
                };
                if in_window && block.role == "user" {
                    session_has_in_window_user = true;
                }
                passages.push(Passage {
                    block: index,
                    range,
                    line: span.line + 1 + lines,
                    terms,
                    title_terms: HashSet::new(),
                    in_window,
                });
            }
            if passages.len() == first {
                continue; // An empty message has nothing to show.
            }
            for (ids, quote) in block_title_ids {
                session_has_lexical = true;
                let holds_quote = |p: &Passage| {
                    collapse_whitespace(&block.content[p.range.0..p.range.1]).contains(quote)
                };
                let at = passages[first..].iter().position(holds_quote).unwrap_or(0) + first;
                passages[at].title_terms.extend(ids);
                if !clock.windows.is_empty() && !passages[at].in_window {
                    let pr = passages[at].range;
                    let text = &block.content[pr.0..word_end(&block.content, pr.1)];
                    passages[at].in_window = clock.passage_in_window(block, said_info, text);
                }
            }
        }
        if !session_has_lexical && passages.iter().any(|p| p.in_window) {
            time_only_non_lexical_sessions += 1;
        }
        sessions.push(Session {
            entry,
            path,
            blocks,
            passages,
        });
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
    stats: Stats,
}

impl View<'_> {
    fn window(&self, session: usize, passage: usize, cap: usize) -> SearchWindow {
        let s = &self.sessions[session];
        let p = &s.passages[passage];
        let block = &s.blocks[p.block];
        let text = &block.content[p.range.0..word_end(&block.content, p.range.1)];
        let start = excerpt_start_preserving_time(
            text,
            &p.terms.hits,
            &self.stats.idf,
            cap,
            self.clock,
            &block.timestamp,
        );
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

fn score_window_hits(start: usize, cap: usize, hits: &[(usize, usize)], idf: &[f64]) -> (f64, usize) {
    let end = start + cap;
    let mut inside = vec![0usize; idf.len()];
    for &(id, at) in hits {
        if at >= start && at < end {
            inside[id] += 1;
        }
    }
    let mut val = 0.0;
    let mut distinct = 0usize;
    for (n, &w) in inside.iter().zip(idf) {
        if *n > 0 {
            distinct += 1;
            val += w.max(0.05) * (1.0 + 0.08 * (*n - 1) as f64);
        }
    }
    (val, distinct)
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

/// Temporal-anchor-preserving `excerpt_start` (`BUG-2`): shifts the lexical window ONLY when a
/// nearby temporal expression can be included WITHOUT dropping any distinct matched query term
/// (and keeping >=95% of lexical IDF mass), preventing `dates_in(&excerpt)` from losing anchors.
fn excerpt_start_preserving_time(
    text: &str,
    hits: &[(usize, usize)],
    idf: &[f64],
    cap: usize,
    clock: &Clock,
    timestamp: &str,
) -> usize {
    let lex_start = excerpt_start(text, hits, idf, cap);
    let total = text.chars().count();
    if !clock.annotate || total <= cap || hits.is_empty() {
        return lex_start;
    }
    let Some(said) = clock.date_of(timestamp) else {
        return lex_start;
    };
    let mentions = temporal::mentions(text, said);
    if mentions.is_empty() {
        return lex_start;
    }

    // Convert mention byte ranges into character indices once.
    let mut m_chars: Vec<(usize, usize, bool)> = Vec::with_capacity(mentions.len());
    for m in &mentions {
        let cs = text[..m.range.0].chars().count();
        let ce = cs + text[m.range.0..m.range.1].chars().count();
        if ce.saturating_sub(cs) <= cap {
            let in_qwin = !clock.windows.is_empty()
                && (m.span.end - m.span.start).num_days() <= 31
                && clock.windows.iter().any(|w| w.overlaps(&m.span));
            m_chars.push((cs, ce, in_qwin));
        }
    }
    if m_chars.is_empty() {
        return lex_start;
    }

    let count_mentions = |start: usize| -> (usize, usize) {
        let end = start + cap;
        let mut qwin_hits = 0usize;
        let mut any_hits = 0usize;
        for &(cs, ce, in_qwin) in &m_chars {
            if cs >= start && ce <= end {
                any_hits += 1;
                if in_qwin {
                    qwin_hits += 1;
                }
            }
        }
        (qwin_hits, any_hits)
    };

    let (base_val, base_distinct) = score_window_hits(lex_start, cap, hits, idf);
    let mut best_start = lex_start;
    let mut best_rank = (count_mentions(lex_start), base_val);

    let max_start = total - cap;
    let mut candidates = Vec::with_capacity(m_chars.len() * 3);
    for &(cs, ce, _) in &m_chars {
        // Place mention near start (left edge) or near end (right edge)
        candidates.push(cs.min(max_start));
        candidates.push(ce.saturating_sub(cap).min(max_start));
        // Also try keeping mention slightly inset from left edge when nearby hits sit to the right
        candidates.push(cs.saturating_sub(16).min(max_start));
    }
    candidates.sort_unstable();
    candidates.dedup();

    for cand in candidates {
        let m_rank = count_mentions(cand);
        if m_rank <= best_rank.0 {
            continue;
        }
        let (val, distinct) = score_window_hits(cand, cap, hits, idf);
        if distinct >= base_distinct && val >= base_val * 0.95 {
            best_start = cand;
            best_rank = (m_rank, val);
        }
    }
    best_start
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
            pool[i].terms.len() >= 2 || pool[i].terms.iter().any(|&t| page.view.stats.idf[t] >= 1.0)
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
        contents.extend(
            parse_session_with_spans_light(&raw)
                .0
                .blocks
                .into_iter()
                .filter(|b| b.role != NOTICE)
                .map(|b| b.content),
        );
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

/// Fast indexed search path using `state/segidx/` (`S1_v2` Block-Max WAND + discrete interval sidecar).
/// Returns `Ok(None)` to transparently fall back to canonical scan whenever `segidx` is absent,
/// stale, corrupted, externally edited, or vector fallback must run across the full corpus.
#[allow(clippy::too_many_arguments)]
fn try_search_via_segidx(
    store: &ProjectStore,
    request: &SearchRequest,
    config: &SearchTrackConfig,
    query: &Query,
    clock: &Clock,
    time_words: &[Mention],
    time_only: bool,
    words: &str,
    strict: bool,
    range: (Option<NaiveDate>, Option<NaiveDate>),
    limit: usize,
    snippet: usize,
    per_session: usize,
) -> Result<Option<SearchResult>> {
    if config.segidx == SegIdxMode::Off {
        return Ok(None);
    }
    if store.stale_path().try_exists().unwrap_or(true) {
        return Ok(None);
    }
    let segidx_dir = store.segidx_dir();
    if config.segidx == SegIdxMode::ForceRebuild {
        let _ = SegIdxEngine::rebuild_store(store);
    }
    if !segidx_dir.join("manifest_a.bin").exists() && !segidx_dir.join("manifest_b.bin").exists() {
        return Ok(None);
    }

    let mut eng = match SegIdxEngine::open(&segidx_dir) {
        Ok(e) => e,
        Err(_) => return Ok(None),
    };

    // Fast O(1)-metadata path for large stores (`> 256` sessions, no date filter):
    // skips BOTH multi-MiB `index_meta.json` AND `journal.jrn` deserialization!
    let has_date_filter = range.0.is_some() || range.1.is_some();
    let fast_snap = load_valid_rules_snapshot(store).filter(|s| s.session_count > 256);

    let (meta_for_notes, entries_by_sid, total_sessions_scanned): (
        IndexMeta,
        Option<HashMap<String, SessionIndexEntry>>,
        usize,
    ) = if let Some(snap) = fast_snap {
        let meta = IndexMeta {
            rules: snap.rules,
            sessions: Vec::new(),
            retired_rules: snap.retired_rules,
            damaged: snap.damaged,
        };
        if has_date_filter {
            let Ok(sessions_map) = eng.load_sessions_map() else {
                return Ok(None);
            };
            let map: HashMap<String, SessionIndexEntry> = sessions_map
                .iter()
                .map(|(sid, e)| (sid.clone(), e.to_index_entry()))
                .collect();
            let scanned = map.values().filter(|e| in_range(e, range)).count();
            (meta, Some(map), scanned)
        } else {
            (meta, None, snap.session_count)
        }
    } else {
        let Ok(sessions_map) = eng.load_sessions_map() else {
            return Ok(None);
        };
        let meta = store.load_index_meta()?;
        if sessions_map.len() != meta.sessions.len() {
            return Ok(None);
        }
        let mut map = HashMap::with_capacity(meta.sessions.len());
        for s in &meta.sessions {
            let Some(je) = sessions_map.get(&s.session_id) else {
                return Ok(None);
            };
            let rel = session_path(s);
            if je.rel_path != rel {
                return Ok(None);
            }
            let abs = store.root.join(&rel);
            let Ok((sz, mt)) = file_stat(&abs) else {
                return Ok(None);
            };
            if sz != je.file_size || mt != je.file_mtime_ns {
                return Ok(None);
            }
            map.insert(s.session_id.clone(), s.clone());
        }
        let scanned = map.values().filter(|e| in_range(e, range)).count();
        (meta, Some(map), scanned)
    };

    let notes = rule_notes(&meta_for_notes);
    let term_count = query.terms.len();

    // Build ordered term list matching `query.terms` IDs (`0..term_count`)
    let mut term_list = vec![String::new(); term_count];
    for (term, &id) in &query.terms {
        term_list[id] = term.clone();
    }

    // Match active rule titles against query (O(rules), handles dynamic `q06` title hits!)
    let mut title_hit_paths: BTreeSet<String> = BTreeSet::new();
    let mut title_term_dfs = vec![0u64; term_count];
    if !meta_for_notes.rules.is_empty() && !time_only {
        for ((rpath, _), note) in &notes {
            let mut matched_ids: BTreeSet<usize> = BTreeSet::new();
            for (title, _) in &note.current {
                matched_ids.extend(Terms::new(title, query).counts.into_keys());
            }
            if !matched_ids.is_empty() {
                title_hit_paths.insert(rpath.clone());
                for id in matched_ids {
                    title_term_dfs[id] += 1;
                }
            }
        }
    }

    // Compute timezone-safe (±1 day) pre-filter interval for `segidx`
    let prefilter_window: Option<(i32, i32)> = if !clock.windows.is_empty() {
        let lo = clock
            .windows
            .iter()
            .map(|w| naive_date_to_day(w.start))
            .min()
            .unwrap()
            .saturating_sub(1);
        let hi = clock
            .windows
            .iter()
            .map(|w| naive_date_to_day(w.end))
            .max()
            .unwrap()
            .saturating_add(1);
        Some((lo, hi))
    } else {
        None
    };

    let page_number = request.page.max(1);
    // Map `rel_path -> Option<SessionIndexEntry>` for candidate hydration
    let mut candidate_paths: BTreeMap<String, Option<SessionIndexEntry>> = BTreeMap::new();
    let mut add_candidate = |sid: &str, rel_path: &str| {
        if let Some(ref map) = entries_by_sid {
            if let Some(e) = map.get(sid) {
                if in_range(e, range) {
                    candidate_paths
                        .entry(session_path(e))
                        .or_insert_with(|| Some(e.clone()));
                }
            }
        } else {
            candidate_paths.entry(rel_path.to_string()).or_insert(None);
        }
    };

    let mut pruned = false;
    let mut global_df = vec![0u64; term_count];
    let corpus_stats = eng.stats();

    if time_only {
        if let Some((wlo, whi)) = prefilter_window {
            let max_docs = ((page_number * limit + MAX_UNEXPANDED) * 6).max(256);
            let wdocs = eng.find_docs_in_window(wlo, whi, &request.role, max_docs)?;
            for d in wdocs {
                add_candidate(&d.session_id, &d.rel_path);
            }
        }
    } else {
        let scoring_mode = if config.use_bm25f_fielded {
            ScoringMode::FieldedBm25f
        } else {
            ScoringMode::UnifiedBm25
        };
        let initial_k = if strict || page_number > 1 {
            ((page_number * limit + MAX_UNEXPANDED) * 4).max(128)
        } else if total_sessions_scanned > 512 {
            ((limit + MAX_UNEXPANDED) * 2).max(48)
        } else {
            ((limit + MAX_UNEXPANDED) * 4).max(128)
        };
        let mut seg_out = eng.search_candidates(
            &term_list,
            &request.role,
            prefilter_window,
            initial_k,
            scoring_mode,
            false,
        )?;
        // For small/medium corpora (`<= 512` sessions & `<= 4,096` postings), hydrate exact
        // matching set so `matched`, `total_matching_sessions`, `mode=all`, and pagination are bit-exact!
        if seg_out.pruned && total_sessions_scanned <= 512 && seg_out.total_cand_postings <= 4096 {
            seg_out = eng.search_candidates(
                &term_list,
                &request.role,
                prefilter_window,
                4096,
                scoring_mode,
                true,
            )?;
        }
        pruned = seg_out.pruned;
        global_df = seg_out.global_df;

        // If `vector == "auto"` would trigger (`no_match` or `cross_language`), fall back to
        // canonical scan so `by_meaning` can inspect the full corpus cleanly.
        if request.vector == "auto" && !strict {
            let no_match = seg_out.hits.is_empty() && title_hit_paths.is_empty();
            let chinese_ids: Vec<usize> = query
                .terms
                .iter()
                .filter(|(t, _)| t.chars().count() > 1 && t.chars().all(is_cjk))
                .map(|(_, &id)| id)
                .collect();
            let cross_lang = !chinese_ids.is_empty()
                && chinese_ids
                    .iter()
                    .all(|&id| global_df[id] == 0 && title_term_dfs[id] == 0);
            if no_match || cross_lang {
                return Ok(None);
            }
        }

        let mut user_covered_terms: HashSet<usize> = HashSet::new();
        for h in &seg_out.hits {
            add_candidate(&h.doc.session_id, &h.doc.rel_path);
            if h.doc.role == 1 {
                user_covered_terms.extend(&h.matched_term_indices);
            }
        }

        // Ensure assistant gap-fill terms (`Q03`) survive BMW pruning when role == "all"
        if pruned && request.role == "all" {
            for (ti, term) in term_list.iter().enumerate() {
                if global_df[ti] > 0 && !user_covered_terms.contains(&ti) {
                    let gap_out = eng.search_candidates(
                        std::slice::from_ref(term),
                        "assistant",
                        prefilter_window,
                        4,
                        scoring_mode,
                        false,
                    )?;
                    for h in gap_out.hits {
                        add_candidate(&h.doc.session_id, &h.doc.rel_path);
                    }
                }
            }
        }

        // Also pull in-window sessions for `by_time` (`listed_by_time_only`) if query had time words
        if let Some((wlo, whi)) = prefilter_window {
            if !strict {
                let wdocs = eng.find_docs_in_window(wlo, whi, &request.role, (limit + 2) * 6)?;
                for d in wdocs {
                    add_candidate(&d.session_id, &d.rel_path);
                }
            }
        }

        drop(add_candidate);
        for rpath in title_hit_paths {
            if let Some(ref map) = entries_by_sid {
                if let Some(e) = map.values().find(|e| session_path(e) == rpath) {
                    if in_range(e, range) {
                        candidate_paths.entry(rpath).or_insert_with(|| Some(e.clone()));
                    }
                }
            } else {
                candidate_paths.entry(rpath).or_insert(None);
            }
        }
    }

    // Hydrate ONLY candidate `.md` files (deriving `SessionIndexEntry` straight from header when journal skipped)
    let mut sessions = Vec::with_capacity(candidate_paths.len());
    let mut time_only_non_lexical_sessions = 0usize;
    let piece_chars = snippet.max(PIECE);
    for (path, known_entry) in candidate_paths {
        let Ok(raw) = read_file(store, &path) else {
            continue;
        };
        let (parsed, spans) = parse_session_with_spans_light(&raw);
        let entry = known_entry.unwrap_or_else(|| parsed.index_entry(path.clone()));
        if !in_range(&entry, range) {
            continue;
        }
        let blocks = parsed.blocks;
        let mut passages = Vec::new();
        let mut session_has_lexical = false;
        let mut session_has_in_window_user = false;
        let need_non_lexical_window =
            time_only || (!strict && time_only_non_lexical_sessions <= limit);
        for (index, (block, span)) in blocks.iter().zip(&spans).enumerate() {
            if block.role == NOTICE || (request.role != "all" && request.role != block.role) {
                continue;
            }
            let first = passages.len();
            let said_info = clock.said_in_window(block);
            let rule_titles = notes.get(&(path.clone(), block.block_id.clone()));
            let mut block_title_ids: Vec<(Vec<usize>, &str)> = Vec::new();
            if let Some(note) = rule_titles {
                for (title, quote) in &note.current {
                    let ids: Vec<usize> = Terms::new(title, query).counts.into_keys().collect();
                    if !ids.is_empty() {
                        block_title_ids.push((ids, quote.as_str()));
                    }
                }
            }
            for (prange, lines) in pieces(&block.content, piece_chars) {
                let text = &block.content[prange.0..word_end(&block.content, prange.1)];
                let terms = if time_only {
                    Terms::default()
                } else {
                    Terms::new(text, query)
                };
                if !terms.counts.is_empty() {
                    session_has_lexical = true;
                }
                let need_check = !clock.windows.is_empty()
                    && (!terms.counts.is_empty()
                        || !block_title_ids.is_empty()
                        || said_info.is_some_and(|(_, inside)| inside)
                        || (need_non_lexical_window && (time_only || !session_has_in_window_user)));
                let in_window = if need_check {
                    clock.passage_in_window(block, said_info, text)
                } else {
                    false
                };
                if in_window && block.role == "user" {
                    session_has_in_window_user = true;
                }
                passages.push(Passage {
                    block: index,
                    range: prange,
                    line: span.line + 1 + lines,
                    terms,
                    title_terms: HashSet::new(),
                    in_window,
                });
            }
            if passages.len() == first {
                continue;
            }
            for (ids, quote) in block_title_ids {
                session_has_lexical = true;
                let holds_quote = |p: &Passage| {
                    collapse_whitespace(&block.content[p.range.0..p.range.1]).contains(quote)
                };
                let at = passages[first..].iter().position(holds_quote).unwrap_or(0) + first;
                passages[at].title_terms.extend(ids);
                if !clock.windows.is_empty() && !passages[at].in_window {
                    let pr = passages[at].range;
                    let text = &block.content[pr.0..word_end(&block.content, pr.1)];
                    passages[at].in_window = clock.passage_in_window(block, said_info, text);
                }
            }
        }
        if !session_has_lexical && passages.iter().any(|p| p.in_window) {
            time_only_non_lexical_sessions += 1;
        }
        sessions.push(Session {
            entry,
            path,
            blocks,
            passages,
        });
    }
    sessions.sort_by_cached_key(|s| std::cmp::Reverse((s.entry.event_time(), s.entry.session_id.clone())));

    let stats = if !time_only && corpus_stats.live_docs > 0 {
        Stats::from_segidx(corpus_stats, &global_df, &title_term_dfs)
    } else {
        Stats::new_unified(sessions.iter().flat_map(|s| s.passages.iter()), term_count)
    };

    let mut res = assemble_search_result(
        store,
        request,
        config,
        query,
        clock,
        time_words,
        time_only,
        words,
        strict,
        limit,
        snippet,
        per_session,
        &sessions,
        &notes,
        stats,
        total_sessions_scanned,
        pruned,
    )?;
    if pruned {
        res.has_more = true;
    }
    Ok(Some(res))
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
    let config = SearchTrackConfig::from_env();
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

    // Indexed fast path (`state/segidx/`): automatically falls back to canonical scan if absent,
    // corrupted, stale, externally modified, or `TBRAIN_SEGIDX=off`.
    if let Ok(Some(indexed_result)) = try_search_via_segidx(
        store,
        request,
        &config,
        &query,
        &clock,
        &time_words,
        time_only,
        words,
        strict,
        range,
        limit,
        snippet,
        per_session,
    ) {
        return Ok(indexed_result);
    }

    let mut meta = store.load_index_meta()?;
    let notes = rule_notes(&meta);
    let entries: Vec<_> = std::mem::take(&mut meta.sessions).into_iter().filter(|s| in_range(s, range)).collect();
    let total_sessions_scanned = entries.len();
    let sessions = load_sessions(
        store,
        entries,
        &query,
        &request.role,
        snippet.max(PIECE),
        &notes,
        &clock,
        time_only,
        strict,
        limit,
    )?;
    let stats = Stats::new_unified(sessions.iter().flat_map(|s| s.passages.iter()), term_count);
    assemble_search_result(
        store,
        request,
        &config,
        &query,
        &clock,
        &time_words,
        time_only,
        words,
        strict,
        limit,
        snippet,
        per_session,
        &sessions,
        &notes,
        stats,
        total_sessions_scanned,
        false,
    )
}

#[allow(clippy::too_many_arguments)]
fn assemble_search_result(
    store: &ProjectStore,
    request: &SearchRequest,
    config: &SearchTrackConfig,
    query: &Query,
    clock: &Clock,
    time_words: &[Mention],
    time_only: bool,
    words: &str,
    strict: bool,
    limit: usize,
    snippet: usize,
    per_session: usize,
    sessions: &[Session],
    notes: &HashMap<(String, String), RuleNote>,
    stats: Stats,
    total_sessions_scanned: usize,
    _pruned: bool,
) -> Result<SearchResult> {
    let term_count = query.terms.len();
    let hook = NoopTrackHook;
    let view = View {
        sessions,
        notes,
        clock,
        role: &request.role,
        stats,
    };

    // Everything that matches the words.
    let evidence = |session: usize, passage: usize, mut score: f64, terms: Vec<usize>| {
        let s = &sessions[session];
        let block = &s.blocks[s.passages[passage].block];
        if !config.is_baseline() {
            let mut ext = CandidateExt::new();
            hook.adjust_candidate(
                config,
                &s.entry.session_id,
                &block.block_id,
                &block.role,
                &mut score,
                &mut ext,
            );
        }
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
                pool.push(evidence(s, p, view.stats.score(passage), terms.into_iter().collect()));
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
            let (note, places) = by_meaning(store, request, reason, sessions, &pool.iter().map(message).collect());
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
        today: today_str(clock),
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
    let unexpanded_sessions = unexpanded(&pool, &seen, sessions, query, words);
    let coverage_summary = coverage(&pool, user_messages, assistant_messages, request, page_number, has_more, partial, time_only, term_count);
    let (hits, partial_hits) = if partial { (Vec::new(), hits) } else { (hits, Vec::new()) };
    let mut result = SearchResult {
        coverage_summary,
        page: page_number,
        has_more,
        user_messages: if partial { Count::default() } else { user_messages },
        assistant_messages: if partial { Count::default() } else { assistant_messages },
        total_sessions_scanned,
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

fn today_str(clock: &Clock) -> String {
    clock.today.to_string()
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

    #[test]
    fn bug1_passage_local_time_match_prevents_64kib_block_bleed() {
        let tmp = tempfile::tempdir().unwrap();
        let store = ProjectStore::new(tmp.path(), "b1", "B1");
        let spoken = parse_flexible_timestamp("2026-04-01T10:00:00Z").unwrap();
        // Passage 1 mentions March 19th; Passage 3 (after >2,400 chars filler) discusses "zebra_token" with no date.
        let msg = format!(
            "On March 19th we met with the design team.\n{}\nUnrelated later topic: zebra_token configuration.",
            "Ordinary background notes without dates or targets. ".repeat(60)
        );
        store.append_message("codex", "s1", "user", &msg, spoken).unwrap();
        let clock = Some((
            parse_flexible_timestamp("2026-04-02T10:00:00Z").unwrap(),
            temporal::Zone::Fixed(chrono::FixedOffset::east_opt(0).unwrap()),
        ));
        // Search for zebra_token on March 19th: the passage matching zebra_token has NO March 19th mention!
        let r = search_memory(
            &store,
            &SearchRequest {
                query: "zebra_token March 19th".into(),
                clock,
                vector: "off".into(),
                ..Default::default()
            },
        )
        .unwrap();
        let tw = r.time_window.as_ref().unwrap();
        assert_eq!(
            tw.sessions_in_window, 0,
            "March 19th in passage 1 must not bleed in_window onto passage 3"
        );
    }

    #[test]
    fn bug2_anchor_preserving_excerpt_keeps_nearby_date_before_dates_in() {
        let tmp = tempfile::tempdir().unwrap();
        let store = ProjectStore::new(tmp.path(), "b2", "B2");
        let spoken = parse_flexible_timestamp("2026-03-26T10:00:00Z").unwrap();
        // Mention "yesterday" sits 210 chars before lexical hit "quantum_valve" inside a 900-char block,
        // and snippet_chars = 350. Naive centering on quantum_valve (start = hit - 175) would clip "yesterday"!
        let prefix = "intro filler text padding ".repeat(15);
        let between = "technical detail sentence ".repeat(8);
        let suffix = "trailing commentary lines ".repeat(15);
        let msg = format!("{prefix}yesterday we calibrated {between}quantum_valve pressure.{suffix}");
        store.append_message("codex", "s1", "user", &msg, spoken).unwrap();
        let clock = Some((
            parse_flexible_timestamp("2026-03-28T10:00:00Z").unwrap(),
            temporal::Zone::Fixed(chrono::FixedOffset::east_opt(0).unwrap()),
        ));
        let r = search_memory(
            &store,
            &SearchRequest {
                query: "quantum_valve".into(),
                snippet_chars: 350,
                clock,
                vector: "off".into(),
                ..Default::default()
            },
        )
        .unwrap();
        let w = &r.hits[0].windows[0];
        assert!(w.excerpt.contains("quantum_valve"), "{}", w.excerpt);
        assert!(
            w.dates.iter().any(|d| d.text == "yesterday" && d.date == "2026-03-25"),
            "BUG-2: relative-time anchor must be preserved in excerpt dates, got: {:?}",
            w.dates
        );
    }

    #[test]
    fn bug3_unified_stats_gives_commensurable_scores_and_counts_title_terms_in_df() {
        let q = Query::new("alpha beta").unwrap();
        let p_user = Passage {
            block: 0,
            range: (0, 5),
            line: 1,
            terms: Terms::new("alpha", &q),
            title_terms: HashSet::new(),
            in_window: false,
        };
        let mut title_terms = HashSet::new();
        title_terms.insert(*q.terms.get("beta").unwrap());
        let p_asst = Passage {
            block: 1,
            range: (0, 5),
            line: 2,
            terms: Terms::new("alpha", &q),
            title_terms,
            in_window: false,
        };
        let stats = Stats::new_unified([&p_user, &p_asst].into_iter(), q.terms.len());
        let id_alpha = q.terms["alpha"];
        let id_beta = q.terms["beta"];
        // Both passages contain alpha (df=2); title_terms beta has df=1 (not df=0!).
        let expected_beta_idf = (1.0 + (2.0 - 1.0 + 0.5) / (1.0 + 0.5f64)).ln();
        assert!((stats.idf[id_beta] - expected_beta_idf).abs() < 1e-12);
        assert!(stats.idf[id_beta] > stats.idf[id_alpha]);
    }

    #[test]
    fn segidx_corrupt_and_missing_fall_back_cleanly_without_error() {
        let tmp = tempfile::tempdir().unwrap();
        let store = ProjectStore::new(tmp.path(), "fb", "FB");
        let at = parse_flexible_timestamp("2026-05-01T10:00:00Z").unwrap();
        store.append_message("codex", "s1", "user", "fallback_needle_7788 stays searchable", at).unwrap();
        let ok1 = search_memory(
            &store,
            &SearchRequest { query: "fallback_needle_7788".into(), vector: "off".into(), ..Default::default() },
        )
        .unwrap();
        assert_eq!(ok1.hits.len(), 1);

        // Corrupt both manifest slots -> search MUST cleanly fall back to canonical Markdown!
        let sdir = store.segidx_dir();
        std::fs::write(sdir.join("manifest_a.bin"), b"BROKEN").unwrap();
        std::fs::write(sdir.join("manifest_b.bin"), b"BROKEN").unwrap();
        let ok2 = search_memory(
            &store,
            &SearchRequest { query: "fallback_needle_7788".into(), vector: "off".into(), ..Default::default() },
        )
        .unwrap();
        assert_eq!(ok2.hits.len(), 1);
        assert_eq!(ok2.hits[0].windows[0].excerpt, ok1.hits[0].windows[0].excerpt);

        // Delete state/segidx/ entirely -> search MUST still return exact same result!
        std::fs::remove_dir_all(&sdir).unwrap();
        let ok3 = search_memory(
            &store,
            &SearchRequest { query: "fallback_needle_7788".into(), vector: "off".into(), ..Default::default() },
        )
        .unwrap();
        assert_eq!(ok3.hits.len(), 1);
        assert_eq!(ok3.hits[0].windows[0].excerpt, ok1.hits[0].windows[0].excerpt);
    }
}
