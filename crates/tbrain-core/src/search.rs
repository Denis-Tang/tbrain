//! docs/SEARCH.md: finding the user's words, the unit being a message. No model is called except
//! the optional local embedder of docs/VECTOR.md, and only when words find nothing.
use crate::origin::NOTICE;
use crate::r1_hooks::{SearchTrackConfig, SegIdxMode};
use crate::r2_unified::{
    self, block_id_sort_key, compute_fallback_byte_cap, detect_cross_lingual_gap,
    dual_channel_user_share, evaluate_vector_gate, extract_lexicon_candidates, extract_prose_terms,
    project_field_spans, render_lexicon_note, select_lexicon_expansions, select_onehop_bridge_terms,
    select_preferred_prose_span, select_rm3_expansion_terms, split_fields_with_adoption,
    GovernanceCatalog, GuardedFields, LexiconAuditNote, ProvenanceSet, RuleJoinValue,
    SelectedLexiconTerm, TblexLexicon, U2FieldStats, U2PassageTerms, U2Query,
    CLEAN_ASSISTANT_EXCERPT_CAP, EXPANSION_MIN_SESSIONS, MAX_FALLBACK_CHARS,
    MAX_FALLBACK_SESSIONS, ONEHOP_MAX_POSTINGS_PER_TERM, ONEHOP_TOP_SEEDS, RM3_MAX_DF_ABS,
    RM3_TOP_SEEDS,
};
use crate::read::{date_range, in_range, read_file, session_path, validate_role};
use crate::segidx::{
    bm25_idf, file_stat, load_valid_rules_snapshot, naive_date_to_day, non_code_text,
    seek_verified_block, CorpusStats, FieldKind, ScoringMode, SegIdxEngine,
};
use crate::storage::{
    collapse_whitespace, parse_flexible_timestamp, parse_session_with_spans_light, parse_source_ref,
    IndexMeta, MessageBlock, ProjectStore, SessionIndexEntry,
};
use crate::temporal::{self, Mention, Span, Zone};
use crate::text::{is_cjk, stop_word, tokenize};
use crate::vector::{self, EmbedderRef, VectorCache, CHUNK_MAX_TOKENS, CHUNK_STRIDE_TOKENS};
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
    /// "off" (default, pure non-vector); "auto": a local embedding model answers when words find nothing (docs/VECTOR.md).
    pub vector: String,
    /// Injected embedder for tests; otherwise the installed `tbrain-embed` helper.
    #[serde(skip)]
    pub embedder: Option<EmbedderRef>,
    /// Normalized current Git worktree root path for formal scope isolation.
    #[serde(default)]
    pub worktree: Option<String>,
}

impl SearchRequest {
    /// Attach the caller's active Git worktree path for strict normalized worktree-scope governance.
    pub fn with_worktree(mut self, worktree: impl Into<String>) -> Self {
        let wt = worktree.into();
        self.worktree = (!wt.trim().is_empty()).then_some(wt);
        self
    }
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
            vector: "off".into(),
            embedder: None,
            worktree: None,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lexicon: Option<LexiconAuditNote>,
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
    u2_terms: Option<U2PassageTerms>,
    /// Query words in the titles of current rules these words back.
    title_terms: HashSet<usize>,
    in_window: bool,
}

struct Session {
    entry: SessionIndexEntry,
    path: String,
    worktree: String,
    blocks: Vec<MessageBlock>,
    block_fields: Vec<GuardedFields>,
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
fn hydrate_session_from_raw(
    entry: SessionIndexEntry,
    path: String,
    raw: &str,
    query: &Query,
    u2_query: Option<&U2Query>,
    role: &str,
    piece_chars: usize,
    notes: &HashMap<(String, String), RuleNote>,
    catalog: &GovernanceCatalog,
    gov_active: bool,
    clock: &Clock,
    time_only: bool,
    need_non_lexical_window: bool,
) -> (Session, bool) {
    let (parsed, spans) = parse_session_with_spans_light(raw);
    let worktree = parsed.worktree;
    let blocks = parsed.blocks;
    let mut block_fields = Vec::with_capacity(blocks.len());
    let mut passages = Vec::new();
    let mut session_has_lexical = false;
    let mut session_has_in_window_user = false;
    for (index, (block, span)) in blocks.iter().zip(&spans).enumerate() {
        let backs_active = gov_active && catalog.backs_active_rule(&path, &block.block_id);
        let gf = split_fields_with_adoption(&block.content, backs_active, gov_active);
        block_fields.push(gf);
        if block.role == NOTICE || (role != "all" && role != block.role) {
            continue;
        }
        let first = passages.len();
        let said_info = clock.said_in_window(block);
        let rule_titles = notes.get(&(path.clone(), block.block_id.clone()));
        let mut block_title_ids: Vec<(Vec<usize>, &str)> = Vec::new();
        if let Some(note) = rule_titles {
            for (title, quote) in &note.current {
                let ids: Vec<usize> = if let Some(u2q) = u2_query {
                    let gf_t = split_fields_with_adoption(title, false, false);
                    U2PassageTerms::build(title, gf_t.spans, u2q)
                        .matched_ids()
                        .into_iter()
                        .collect()
                } else {
                    Terms::new(title, query).counts.into_keys().collect()
                };
                if !ids.is_empty() {
                    block_title_ids.push((ids, quote.as_str()));
                }
            }
        }
        for (range, lines) in pieces(&block.content, piece_chars) {
            let end = word_end(&block.content, range.1);
            let text = &block.content[range.0..end];
            let (terms, u2_terms, has_hit) = if time_only {
                (Terms::default(), None, false)
            } else if let Some(u2q) = u2_query {
                let pspans = project_field_spans(&block_fields[index].spans, (range.0, end));
                let u2p = U2PassageTerms::build(text, pspans, u2q);
                let hit = !u2p.prose_tf.is_empty()
                    || !u2p.code_tf.is_empty()
                    || !u2p.quoted_tf.is_empty();
                (Terms::default(), Some(u2p), hit)
            } else {
                let t = Terms::new(text, query);
                let hit = !t.counts.is_empty();
                (t, None, hit)
            };
            if has_hit {
                session_has_lexical = true;
            }
            let need_check = !clock.windows.is_empty()
                && (has_hit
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
                u2_terms,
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
    let non_lex_in_window = !session_has_lexical && passages.iter().any(|p| p.in_window);
    (
        Session {
            entry,
            path,
            worktree,
            blocks,
            block_fields,
            passages,
        },
        non_lex_in_window,
    )
}

#[allow(clippy::too_many_arguments)]
fn load_sessions(
    store: &ProjectStore,
    entries: Vec<SessionIndexEntry>,
    query: &Query,
    u2_query: Option<&U2Query>,
    role: &str,
    piece_chars: usize,
    notes: &HashMap<(String, String), RuleNote>,
    catalog: &GovernanceCatalog,
    gov_active: bool,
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
        let need_non_lexical_window =
            time_only || (!strict && time_only_non_lexical_sessions <= limit);
        let (session, non_lex_in_window) = hydrate_session_from_raw(
            entry,
            path,
            &raw,
            query,
            u2_query,
            role,
            piece_chars,
            notes,
            catalog,
            gov_active,
            clock,
            time_only,
            need_non_lexical_window,
        );
        if non_lex_in_window {
            time_only_non_lexical_sessions += 1;
        }
        sessions.push(session);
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
    from_expansion: bool,
}

/// Everything needed to turn a passage into what the reader sees.
struct View<'a> {
    sessions: &'a [Session],
    notes: &'a HashMap<(String, String), RuleNote>,
    gov_labels: &'a HashMap<(usize, usize), String>,
    gov_active: bool,
    no_gov: bool,
    clock: &'a Clock,
    role: &'a str,
    stats: Stats,
    u2_stats: Option<&'a U2FieldStats>,
}

impl View<'_> {
    fn window(&self, session: usize, passage: usize, cap: usize) -> SearchWindow {
        let s = &self.sessions[session];
        let p = &s.passages[passage];
        let block = &s.blocks[p.block];
        let text = &block.content[p.range.0..word_end(&block.content, p.range.1)];

        // IDF-weighted prose-vs-code snippet seek (preserving BUG-2 temporal anchors inside chosen span!)
        let (excerpt, from_byte_in_passage) = if let (Some(u2p), Some(u2s)) =
            (p.u2_terms.as_ref(), self.u2_stats)
        {
            if let Some((ps, pe)) =
                select_preferred_prose_span(text, u2p, &u2s.idf, &u2s.weights, cap)
            {
                let sub_text = &text[ps..pe];
                let ps_chars = text[..ps].chars().count();
                let pe_chars = ps_chars + sub_text.chars().count();
                let sub_hits: Vec<(usize, usize)> = u2p
                    .hits
                    .iter()
                    .filter(|&&(_, c, _)| c >= ps_chars && c < pe_chars)
                    .map(|&(id, c, _)| (id, c - ps_chars))
                    .collect();
                let sub_start = excerpt_start_preserving_time(
                    sub_text,
                    &sub_hits,
                    &u2s.idf,
                    cap,
                    self.clock,
                    &block.timestamp,
                );
                let sub_from = sub_text
                    .char_indices()
                    .nth(sub_start)
                    .map_or(sub_text.len(), |(b, _)| b);
                let ex: String = sub_text[sub_from..].chars().take(cap).collect();
                (ex, ps + sub_from)
            } else {
                let flat_hits: Vec<(usize, usize)> =
                    u2p.hits.iter().map(|&(id, c, _)| (id, c)).collect();
                let start = excerpt_start_preserving_time(
                    text,
                    &flat_hits,
                    &u2s.idf,
                    cap,
                    self.clock,
                    &block.timestamp,
                );
                let from = text.char_indices().nth(start).map_or(text.len(), |(b, _)| b);
                let ex: String = text[from..].chars().take(cap).collect();
                (ex, from)
            }
        } else {
            let start = excerpt_start_preserving_time(
                text,
                &p.terms.hits,
                &self.stats.idf,
                cap,
                self.clock,
                &block.timestamp,
            );
            let from = text.char_indices().nth(start).map_or(text.len(), |(b, _)| b);
            let ex: String = text[from..].chars().take(cap).collect();
            (ex, from)
        };

        let truncated = excerpt.len() < block.content.len();
        SearchWindow {
            block_id: block.block_id.clone(),
            role: block.role.clone(),
            timestamp: block.timestamp.clone(),
            days_ago: self.clock.date_of(&block.timestamp).filter(|_| self.clock.annotate).map(|d| self.clock.days_ago(d)),
            rule: self.rule_label_for_block(session, s, p.block, block),
            line: if truncated { p.line + text[..from_byte_in_passage].matches('\n').count() } else { 0 },
            truncated,
            context: self.context(session, s, p.block),
            dates: self.clock.dates_in(&excerpt, &block.timestamp),
            excerpt,
            by_meaning: false,
        }
    }

    fn rule_label_for_block(
        &self,
        session_idx: usize,
        s: &Session,
        block_idx: usize,
        block: &MessageBlock,
    ) -> Option<String> {
        if self.no_gov {
            return None;
        }
        let base = self
            .notes
            .get(&(s.path.clone(), block.block_id.clone()))
            .map(|n| n.label.clone());
        let gov = self.gov_labels.get(&(session_idx, block_idx)).cloned();
        match (base, gov) {
            (Some(b), Some(g)) if !g.is_empty() && !b.contains(&g) => Some(format!("{b}；{g}")),
            (Some(b), _) => Some(b),
            (None, Some(g)) if !g.is_empty() => Some(g),
            (None, _) => None,
        }
    }

    fn context(&self, session_idx: usize, s: &Session, block: usize) -> Option<Context> {
        let own = &s.blocks[block];
        let user = own.role == "user";
        if self.role != "all" || (user && own.content.trim().chars().count() > SHORT_MESSAGE) {
            return None;
        }
        let before_idx = s.blocks[..block]
            .iter()
            .enumerate()
            .rev()
            .find(|(_, b)| b.role != NOTICE)
            .filter(|(_, b)| (b.role == "user") != user)
            .map(|(i, _)| i)?;
        // Never re-quote a user-rejected assistant proposal raw inside the rejecting user's own turn
        // (strictly gated on `self.gov_active` so `no_gov` has ZERO residual governance effect!).
        if self.gov_active && user && r2_unified::is_user_rejection(&own.content) {
            return None;
        }
        let before = &s.blocks[before_idx];
        let text = collapse_whitespace(&before.content);
        let n = text.chars().count();
        let text = if user {
            text.chars().skip(n.saturating_sub(160)).collect()
        } else {
            text.chars().take(80).collect()
        };
        Some(Context {
            block_id: before.block_id.clone(),
            role: before.role.clone(),
            // Propagate formal rule state (e.g. retired rule on U1 in Q06), NOT rejected-assistant
            // turn tags onto the rejecting user turn's own context!
            rule: if self.no_gov {
                None
            } else if user {
                self.notes
                    .get(&(s.path.clone(), before.block_id.clone()))
                    .map(|n| n.label.clone())
            } else {
                self.rule_label_for_block(session_idx, s, before_idx, before)
            },
            text,
        })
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
#[allow(clippy::too_many_arguments)]
fn fill_page(
    page: &mut Page,
    pool: &mut [Evidence],
    seen: &HashSet<usize>,
    limit: usize,
    per_session: usize,
    snippet: usize,
    use_dual_channel: bool,
    assistant_intent: bool,
    top_user: f64,
    top_assistant: f64,
    clean_assistant_cap: usize,
) {
    let by_rank = |a: &Evidence, b: &Evidence| b.score.total_cmp(&a.score).then(b.at.cmp(&a.at)).then(a.passage.cmp(&b.passage));
    let mut order: Vec<usize> = (0..pool.len()).filter(|&i| !pool[i].shown).collect();
    order.sort_by(|&a, &b| by_rank(&pool[a], &pool[b]));

    // 1. The best user message of each session, sessions not shown on earlier pages first.
    let mut met = HashSet::new();
    let mut firsts: Vec<usize> = order.iter().copied()
        .filter(|&i| pool[i].user && met.insert(pool[i].session))
        .collect();
    firsts.sort_by_key(|&i| seen.contains(&pool[i].session));
    let idf_ref: &[f64] = page
        .view
        .u2_stats
        .map(|s| s.idf.as_slice())
        .unwrap_or(&page.view.stats.idf);
    if firsts.len() > limit && limit > 1 && !pool[firsts[limit - 1]].in_window {
        let newest = firsts[..limit].iter().filter_map(|&i| pool[i].at).max();
        let strong = |i: usize| {
            pool[i].terms.len() >= 2
                || pool[i]
                    .terms
                    .iter()
                    .any(|&t| idf_ref.get(t).copied().unwrap_or(0.0) >= 1.0)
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
    let initial_left = page.left;
    let user_share = if use_dual_channel {
        dual_channel_user_share(initial_left, others, assistant_intent, top_user, top_assistant)
    } else if others {
        initial_left * 2 / 3
    } else {
        initial_left
    };
    let items: Vec<_> = firsts.iter().map(|&i| (pool[i].session, pool[i].passage)).collect();
    let cap = page.shared_cap(&items, user_share, snippet);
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

    if use_dual_channel && others {
        // Role-normalized dual-channel packing: reserve assistant channel (`25%` or `40%`),
        // allow clean assistant excerpts up to `clean_assistant_cap`, then reclaim unused share for user!
        let asst_budget = initial_left.saturating_sub(user_share);
        let mut asst_spent = 0usize;
        for &i in &order {
            let e = &pool[i];
            let on_page = page.windows_of(e.session);
            if e.shown || e.user || on_page >= per_session || (on_page == 0 && page.hits.len() >= limit) {
                continue;
            }
            if asst_spent >= asst_budget {
                break;
            }
            let before = page.left;
            if !page.add(e.session, e.passage, clean_assistant_cap, false) {
                break;
            }
            asst_spent += before.saturating_sub(page.left);
            pool[i].shown = true;
        }
        // Reclaim unused budget for additional user messages first, then remaining assistant messages.
        for user in [true, false] {
            let wcap = if user { snippet } else { clean_assistant_cap };
            for &i in &order {
                let e = &pool[i];
                let on_page = page.windows_of(e.session);
                if e.shown || e.user != user || on_page >= per_session || (on_page == 0 && page.hits.len() >= limit) {
                    continue;
                }
                if !page.add(e.session, e.passage, wcap, false) {
                    return;
                }
                pool[i].shown = true;
            }
        }
    } else {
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
}

/// Embeds every message (using 112/80 sliding-window chunks for long messages) ahead of time
/// so the first fallback does not wait. Returns (messages, newly embedded chunks).
pub fn warm_vectors(store: &ProjectStore, embedder: &EmbedderRef) -> Result<(usize, usize)> {
    let mut message_count = 0usize;
    let mut chunk_texts = Vec::new();
    for entry in &store.load_index_meta()?.sessions {
        let raw = read_file(store, &session_path(entry))?;
        for b in parse_session_with_spans_light(&raw)
            .0
            .blocks
            .into_iter()
            .filter(|b| b.role != NOTICE)
        {
            message_count += 1;
            for ch in vector::sliding_window_chunks(&b.content, CHUNK_MAX_TOKENS, CHUNK_STRIDE_TOKENS) {
                chunk_texts.push(ch.text);
            }
        }
    }
    let mut cache = VectorCache::load_for_model(
        VectorCache::path_for(&store.project_id, embedder.0.model()),
        embedder.0.model(),
    );
    let before = cache.len();
    let texts: Vec<&str> = chunk_texts.iter().map(String::as_str).collect();
    cache.warm_entries(embedder.0.as_ref(), &texts)?;
    let added = cache.len() - before;
    cache.save()?;
    Ok((message_count, added))
}

/// docs/VECTOR.md + Hardened `T5`: 112/80 sliding-window MaxSim chunking + `TBV2` model-validated
/// cache. Picks the message closest in meaning from each of the closest sessions, leaving out
/// those `found` by words.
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
    let mut order: Vec<usize> = (0..sessions.len()).collect();
    order.sort_by_key(|&s| std::cmp::Reverse(sessions[s].entry.event_time()));

    // Build sliding-window chunks (112 tok window, 80 tok stride) mapped back to `(session, passage)`
    let mut chunk_owners: Vec<(usize, usize)> = Vec::new();
    let mut chunk_strings: Vec<String> = Vec::new();
    for s in order {
        let mut last = None;
        for (p, passage) in sessions[s].passages.iter().enumerate() {
            if last.replace(passage.block) != Some(passage.block) && !found.contains(&(s, passage.block)) {
                let body = &sessions[s].blocks[passage.block].content;
                for ch in vector::sliding_window_chunks(body, CHUNK_MAX_TOKENS, CHUNK_STRIDE_TOKENS) {
                    // Find the passage holding `ch.byte_start` so long 6KB tail chunks open on the right piece!
                    let best_p = sessions[s]
                        .passages
                        .iter()
                        .enumerate()
                        .find(|(_, pp)| {
                            pp.block == passage.block
                                && ch.byte_start >= pp.range.0
                                && ch.byte_start < pp.range.1
                        })
                        .map_or(p, |(idx, _)| idx);
                    chunk_owners.push((s, best_p));
                    chunk_strings.push(ch.text);
                }
            }
        }
    }
    let texts: Vec<&str> = chunk_strings.iter().map(String::as_str).collect();
    let mut cache = VectorCache::load_for_model(
        VectorCache::path_for(&store.project_id, embedder.0.model()),
        embedder.0.model(),
    );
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
    // MaxSim per (session, block): take max cosine similarity across all sliding-window chunks!
    let mut max_by_msg: HashMap<(usize, usize), (f32, usize)> = HashMap::new();
    for (v, (s, p)) in lookup.vectors.iter().zip(chunk_owners) {
        let Some(vec) = v.as_ref() else { continue };
        let sim = vector::dot(&query, vec);
        if !sim.is_finite() {
            continue;
        }
        let blk = sessions[s].passages[p].block;
        let entry = max_by_msg.entry((s, blk)).or_insert((f32::NEG_INFINITY, p));
        if sim > entry.0 {
            *entry = (sim, p);
        }
    }
    let mut close: Vec<(f32, (usize, usize))> = max_by_msg
        .into_iter()
        .map(|((s, _), (sim, p))| (sim, (s, p)))
        .collect();
    close.sort_by(|a, b| b.0.total_cmp(&a.0).then(a.1.cmp(&b.1)));
    let mut met = HashSet::new();
    close.retain(|(_, (s, _))| met.insert(*s));
    close.truncate(MAX_ADDED_BY_MEANING.min(MAX_FALLBACK_SESSIONS));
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
    u2_query: Option<&U2Query>,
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

    let ablate = config.ablate;
    let notes = if ablate.no_gov {
        HashMap::new()
    } else {
        rule_notes(&meta_for_notes)
    };
    let catalog = GovernanceCatalog::build(&meta_for_notes, &request.query);
    let active_terms = u2_query.map_or(&query.terms, |u| &u.terms);
    let term_count = active_terms.len();

    let mut term_list = vec![String::new(); term_count];
    for (term, &id) in active_terms {
        term_list[id] = term.clone();
    }

    // Match active rule titles against query (O(rules), handles dynamic `q06` title hits!)
    let mut title_hit_paths: BTreeSet<String> = BTreeSet::new();
    let mut title_term_dfs = vec![0u64; term_count];
    if !meta_for_notes.rules.is_empty() && !time_only {
        for ((rpath, _), note) in &notes {
            let mut matched_ids: BTreeSet<usize> = BTreeSet::new();
            for (title, _) in &note.current {
                if let Some(u2q) = u2_query {
                    let gf_t = split_fields_with_adoption(title, false, false);
                    matched_ids.extend(U2PassageTerms::build(title, gf_t.spans, u2q).matched_ids());
                } else {
                    matched_ids.extend(Terms::new(title, query).counts.into_keys());
                }
            }
            if !matched_ids.is_empty() {
                title_hit_paths.insert(rpath.clone());
                for id in matched_ids {
                    title_term_dfs[id] += 1;
                }
            }
        }
    }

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
    let mut segidx_exp_dfs: HashMap<String, u64> = HashMap::new();
    let mut preselected_lexicon: Option<(Vec<SelectedLexiconTerm>, Option<LexiconAuditNote>)> = None;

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

        // 1. Public `TBLEX01` CC-CEDICT Bilingual Bridge (explicit `TBRAIN_LEXICON_PATH` ONLY,
        //    strict pinned SHA-256 verification, lazy-loaded ONLY on unmatched terms/gap!)
        if !ablate.no_lexicon && !strict {
            let (cross_lingual_gap, unmatched_frac) =
                detect_cross_lingual_gap(&request.query, active_terms, |t| {
                    active_terms
                        .get(t)
                        .map_or(0, |&id| global_df[id].saturating_add(title_term_dfs[id]))
                });
            let need_lex = cross_lingual_gap
                || unmatched_frac >= 0.20
                || (seg_out.hits.is_empty() && title_hit_paths.is_empty());
            if need_lex {
                if let Some(lex_path) = TblexLexicon::resolve_path() {
                    if let Ok(lex) = TblexLexicon::load_cached(&lex_path) {
                        let (verified, permitted) = lex.verify_for_expansion();
                        if permitted {
                            let raw_cands = extract_lexicon_candidates(
                                &lex,
                                &request.query,
                                active_terms,
                                |t| {
                                    active_terms.get(t).map_or(0, |&id| {
                                        global_df[id].saturating_add(title_term_dfs[id])
                                    })
                                },
                                cross_lingual_gap,
                            );
                            if !raw_cands.is_empty() {
                                for c in &raw_cands {
                                    if !segidx_exp_dfs.contains_key(&c.target_term) {
                                        let d = eng.term_df(&c.target_term).unwrap_or(0);
                                        segidx_exp_dfs.insert(c.target_term.clone(), d);
                                    }
                                }
                                let (selected, audit_note) = select_lexicon_expansions(
                                    &raw_cands,
                                    corpus_stats.live_docs.max(1),
                                    |t| segidx_exp_dfs.get(t).copied().unwrap_or(0),
                                    verified,
                                );
                                if !selected.is_empty() {
                                    let lex_terms: Vec<String> =
                                        selected.iter().map(|s| s.term.clone()).collect();
                                    let max_df = ((r2_unified::MAX_EXPANSION_DF_FRAC
                                        * corpus_stats.live_docs.max(1) as f64)
                                        .floor() as u64)
                                        .max(1);
                                    if let Ok(lex_hits) = eng.search_expansion_terms(
                                        &lex_terms,
                                        &request.role,
                                        max_df,
                                        (limit * 3).max(36),
                                        scoring_mode,
                                    ) {
                                        for h in &lex_hits {
                                            add_candidate(&h.doc.session_id, &h.doc.rel_path);
                                        }
                                    }
                                    preselected_lexicon = Some((selected, audit_note));
                                }
                            }
                        }
                    }
                }
            }
        }

        // 2. Hardened `T5` Vector Fallback check: fall back to full scan ONLY when `G_V` fires!
        if request.vector == "auto" && !strict {
            let has_lex_hits = !seg_out.hits.is_empty()
                || !title_hit_paths.is_empty()
                || preselected_lexicon.as_ref().is_some_and(|(s, _)| !s.is_empty());
            let present_ids: HashSet<usize> = (0..term_count)
                .filter(|&id| global_df[id] > 0 || title_term_dfs[id] > 0)
                .collect();
            let hit_labels: Vec<Option<&str>> = if ablate.no_gov {
                Vec::new()
            } else {
                seg_out
                    .hits
                    .iter()
                    .map(|h| {
                        notes
                            .get(&(h.doc.rel_path.clone(), h.doc.block_id.clone()))
                            .map(|n| n.label.as_str())
                    })
                    .collect()
            };
            let has_structural_filter = has_date_filter || request.role != "all";
            let lexicon_resolved = preselected_lexicon.as_ref().is_some_and(|(s, _)| !s.is_empty());
            let (gate_active_rules, gate_retired_rules): (&[_], &[_]) = if ablate.no_gov {
                (&[], &[])
            } else {
                (&meta_for_notes.rules, &meta_for_notes.retired_rules)
            };
            let gate = evaluate_vector_gate(
                &request.vector,
                time_only,
                strict,
                config.t5_vector_gate,
                &request.query,
                active_terms,
                &present_ids,
                gate_active_rules,
                gate_retired_rules,
                &hit_labels,
                has_lex_hits,
                has_structural_filter,
                if has_lex_hits { 0.5 } else { 0.0 },
                lexicon_resolved,
            );
            if gate.should_trigger {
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

        // 3. Bounded Prose-Gated RM3 (`!no_rm3`) & Bounded 1-Hop Bridge (`!no_1hop`) out of `segidx`
        //    Authority-clean PRF: exclude known superseded/retired blocks from feedback seeds
        //    whenever clean non-stale seeds exist (unless in Historical Audit Mode).
        if !strict
            && (!ablate.no_rm3 || !ablate.no_1hop)
            && total_sessions_scanned >= EXPANSION_MIN_SESSIONS
            && !seg_out.hits.is_empty()
        {
            let gov_active = !ablate.no_gov && !config.is_baseline();
            let is_known_stale = |rel_path: &str, block_id: &str| -> bool {
                gov_active
                    && !catalog.historical_audit
                    && catalog
                        .block_states
                        .get(&(rel_path.to_string(), block_id.to_string()))
                        .is_some_and(|sum| sum.join_value() == RuleJoinValue::NEGATED)
            };
            let has_clean_seg_seed = seg_out
                .hits
                .iter()
                .any(|h| !is_known_stale(&h.doc.rel_path, &h.doc.block_id));
            let seed_cap = RM3_TOP_SEEDS.max(ONEHOP_TOP_SEEDS);
            let mut seed_hits: Vec<_> = seg_out
                .hits
                .iter()
                .filter(|h| {
                    h.doc.role == 1
                        && (!has_clean_seg_seed || !is_known_stale(&h.doc.rel_path, &h.doc.block_id))
                })
                .take(seed_cap)
                .collect();
            if seed_hits.is_empty() {
                seed_hits = seg_out
                    .hits
                    .iter()
                    .filter(|h| !has_clean_seg_seed || !is_known_stale(&h.doc.rel_path, &h.doc.block_id))
                    .take(seed_cap)
                    .collect();
            }
            let mut rm3_seeds = Vec::with_capacity(seed_hits.len());
            let mut hop_seeds = Vec::with_capacity(seed_hits.len());
            for (idx, h) in seed_hits.iter().enumerate() {
                if let Ok((body, _, _)) = seek_verified_block(store, &h.doc) {
                    let backs = gov_active && catalog.backs_active_rule(&h.doc.rel_path, &h.doc.block_id);
                    let gf = split_fields_with_adoption(&body, backs, gov_active);
                    let (tf, dl) = extract_prose_terms(&body, &gf.spans);
                    if !tf.is_empty() {
                        if !ablate.no_1hop && hop_seeds.len() < ONEHOP_TOP_SEEDS {
                            hop_seeds.push((idx, h.score, tf.clone()));
                        }
                        if !ablate.no_rm3 && rm3_seeds.len() < RM3_TOP_SEEDS {
                            rm3_seeds.push((h.score, tf, dl));
                        }
                    }
                }
            }
            let live_docs = corpus_stats.live_docs.max(1);
            if !ablate.no_rm3 && !rm3_seeds.is_empty() {
                let rm3_terms = select_rm3_expansion_terms(&rm3_seeds, active_terms, live_docs, |t| {
                    if let Some(&d) = segidx_exp_dfs.get(t) {
                        return d;
                    }
                    let d = eng.term_df(t).unwrap_or(0);
                    segidx_exp_dfs.insert(t.to_string(), d);
                    d
                });
                if !rm3_terms.is_empty() {
                    let terms_only: Vec<String> = rm3_terms.into_iter().map(|(t, _)| t).collect();
                    let max_df = ((live_docs as f64 * 0.10).floor() as u64)
                        .max(3)
                        .min(RM3_MAX_DF_ABS);
                    if let Ok(exp_hits) = eng.search_expansion_terms(
                        &terms_only,
                        &request.role,
                        max_df,
                        (limit * 2).max(24),
                        scoring_mode,
                    ) {
                        for h in exp_hits {
                            add_candidate(&h.doc.session_id, &h.doc.rel_path);
                        }
                    }
                }
            }
            if !ablate.no_1hop && !hop_seeds.is_empty() {
                let hop_terms = select_onehop_bridge_terms(&hop_seeds, active_terms, live_docs, |t| {
                    if let Some(&d) = segidx_exp_dfs.get(t) {
                        return d;
                    }
                    let d = eng.term_df(t).unwrap_or(0);
                    segidx_exp_dfs.insert(t.to_string(), d);
                    d
                });
                let max_df = ((live_docs as f64 * 0.06).floor() as u64)
                    .max(4)
                    .min(RM3_MAX_DF_ABS);
                let mut seen_hop: HashSet<String> = HashSet::new();
                for (_, term, _) in hop_terms {
                    if !seen_hop.insert(term.clone()) {
                        continue;
                    }
                    if let Ok(bhits) = eng.search_expansion_terms(
                        std::slice::from_ref(&term),
                        &request.role,
                        max_df,
                        ONEHOP_MAX_POSTINGS_PER_TERM,
                        scoring_mode,
                    ) {
                        for h in bhits {
                            add_candidate(&h.doc.session_id, &h.doc.rel_path);
                        }
                    }
                }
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

    let mut sessions = Vec::with_capacity(candidate_paths.len());
    let mut time_only_non_lexical_sessions = 0usize;
    let piece_chars = snippet.max(PIECE);
    for (path, known_entry) in candidate_paths {
        let Ok(raw) = read_file(store, &path) else {
            continue;
        };
        let entry = match known_entry {
            Some(e) => e,
            None => parse_session_with_spans_light(&raw).0.index_entry(path.clone()),
        };
        if !in_range(&entry, range) {
            continue;
        }
        let need_non_lexical_window =
            time_only || (!strict && time_only_non_lexical_sessions <= limit);
        let gov_active = !ablate.no_gov && !config.is_baseline();
        let (session, non_lex_in_window) = hydrate_session_from_raw(
            entry,
            path,
            &raw,
            query,
            u2_query,
            &request.role,
            piece_chars,
            &notes,
            &catalog,
            gov_active,
            clock,
            time_only,
            need_non_lexical_window,
        );
        if non_lex_in_window {
            time_only_non_lexical_sessions += 1;
        }
        sessions.push(session);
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
        u2_query,
        clock,
        time_words,
        time_only,
        words,
        strict,
        has_date_filter,
        limit,
        snippet,
        per_session,
        &sessions,
        &meta_for_notes,
        &notes,
        &catalog,
        stats,
        Some(corpus_stats),
        (!segidx_exp_dfs.is_empty()).then_some(&segidx_exp_dfs),
        preselected_lexicon,
        total_sessions_scanned,
        pruned,
    )?;
    if pruned {
        res.has_more = true;
    }
    Ok(Some(res))
}

pub fn search_memory(store: &ProjectStore, request: &SearchRequest) -> Result<SearchResult> {
    search_memory_with_config(store, request, SearchTrackConfig::from_env())
}

pub(crate) fn search_memory_with_config(
    store: &ProjectStore,
    request: &SearchRequest,
    config: SearchTrackConfig,
) -> Result<SearchResult> {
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
    let time_only = !time_words.is_empty() && lexical.is_none();
    let words = lexical.as_deref().unwrap_or(&request.query);
    let clock = Clock {
        tz,
        today,
        windows: time_words.iter().take(MAX_TIME_WORDS).map(|m| m.span.widened()).collect(),
        annotate: request.time == "auto",
    };
    let query = Query::new(words)?;
    let u2_query = (!config.ablate.no_fielded && !config.is_baseline())
        .then(|| U2Query::build(words, &request.query))
        .transpose()?;
    let strict = request.mode == "all" && !time_only;
    let range = date_range(request.since.as_deref(), request.until.as_deref())?;
    let has_date_filter = range.0.is_some() || range.1.is_some();
    let limit = request.limit.clamp(1, 50);
    let snippet = request.snippet_chars.clamp(1, 60_000);
    let per_session = request.max_windows.clamp(1, 20);

    if let Ok(Some(indexed_result)) = try_search_via_segidx(
        store,
        request,
        &config,
        &query,
        u2_query.as_ref(),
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
    let notes = if config.ablate.no_gov {
        HashMap::new()
    } else {
        rule_notes(&meta)
    };
    let catalog = GovernanceCatalog::build(&meta, &request.query);
    let entries: Vec<_> = std::mem::take(&mut meta.sessions).into_iter().filter(|s| in_range(s, range)).collect();
    let total_sessions_scanned = entries.len();
    let gov_active = !config.ablate.no_gov && !config.is_baseline();
    let sessions = load_sessions(
        store,
        entries,
        &query,
        u2_query.as_ref(),
        &request.role,
        snippet.max(PIECE),
        &notes,
        &catalog,
        gov_active,
        &clock,
        time_only,
        strict,
        limit,
    )?;

    let active_term_count = u2_query.as_ref().map_or(query.terms.len(), |u| u.terms.len());
    let stats = if u2_query.is_some() {
        let mut df = vec![0usize; active_term_count];
        let mut count = 0usize;
        let mut length = 0usize;
        let mut seen_ids = Vec::new();
        for p in sessions.iter().flat_map(|s| s.passages.iter()) {
            count += 1;
            seen_ids.clear();
            if let Some(ref u2p) = p.u2_terms {
                length += u2p.dl_prose + u2p.dl_code + u2p.dl_quoted;
                seen_ids.extend(u2p.prose_tf.keys().copied());
                seen_ids.extend(u2p.code_tf.keys().copied());
                seen_ids.extend(u2p.quoted_tf.keys().copied());
            }
            seen_ids.extend(p.title_terms.iter().copied());
            seen_ids.sort_unstable();
            seen_ids.dedup();
            for &id in &seen_ids {
                if id < df.len() {
                    df[id] += 1;
                }
            }
        }
        let idf = df
            .into_iter()
            .map(|n| (1.0 + (count as f64 - n as f64 + 0.5) / (n as f64 + 0.5)).ln())
            .collect();
        Stats {
            idf,
            average: (length as f64 / count.max(1) as f64).max(1.0),
        }
    } else {
        Stats::new_unified(sessions.iter().flat_map(|s| s.passages.iter()), active_term_count)
    };

    assemble_search_result(
        store,
        request,
        &config,
        &query,
        u2_query.as_ref(),
        &clock,
        &time_words,
        time_only,
        words,
        strict,
        has_date_filter,
        limit,
        snippet,
        per_session,
        &sessions,
        &meta,
        &notes,
        &catalog,
        stats,
        None,
        None,
        None,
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
    u2_query: Option<&U2Query>,
    clock: &Clock,
    time_words: &[Mention],
    time_only: bool,
    words: &str,
    strict: bool,
    has_date_filter: bool,
    limit: usize,
    snippet: usize,
    per_session: usize,
    sessions: &[Session],
    meta: &IndexMeta,
    notes: &HashMap<(String, String), RuleNote>,
    catalog: &GovernanceCatalog,
    stats: Stats,
    segidx_corpus: Option<CorpusStats>,
    segidx_exp_dfs: Option<&HashMap<String, u64>>,
    preselected_lexicon: Option<(Vec<SelectedLexiconTerm>, Option<LexiconAuditNote>)>,
    total_sessions_scanned: usize,
    _pruned: bool,
) -> Result<SearchResult> {
    let ablate = config.ablate;
    let use_fielded = u2_query.is_some() && !ablate.no_fielded && !config.is_baseline();
    let active_terms = u2_query.map_or(&query.terms, |u| &u.terms);
    let term_count = active_terms.len();

    // Build unified corpus-wide `U2FieldStats` when fielded retrieval is active
    let u2_stats: Option<U2FieldStats> = u2_query.filter(|_| use_fielded).map(|u2q| {
        let (avg_p, avg_c, avg_q) = if let Some(cs) = segidx_corpus.filter(|c| c.live_docs > 0) {
            (cs.avgdl_prose(), cs.avgdl_code(), cs.avgdl_quoted())
        } else {
            let mut n = 0usize;
            let (mut sp, mut sc, mut sq) = (0usize, 0usize, 0usize);
            for p in sessions.iter().flat_map(|s| s.passages.iter()) {
                n += 1;
                if let Some(ref u2p) = p.u2_terms {
                    sp += u2p.dl_prose;
                    sc += u2p.dl_code;
                    sq += u2p.dl_quoted;
                }
            }
            let nf = n.max(1) as f64;
            (sp as f64 / nf, sc as f64 / nf, sq as f64 / nf)
        };
        U2FieldStats::from_counts(stats.idf.clone(), avg_p, avg_c, avg_q, u2q.weights.clone())
    });

    let make_evidence = |session: usize, passage: usize, score: f64, terms: Vec<usize>, from_expansion: bool| {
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
            from_expansion,
        }
    };

    // 1. Primary lexical matching (Fielded BM25F when enabled, else Unified BM25)
    let mut pool = Vec::new();
    for (s, session) in sessions.iter().enumerate().filter(|_| !time_only) {
        for (p, passage) in session.passages.iter().enumerate() {
            if let (Some(u2p), Some(u2s)) = (passage.u2_terms.as_ref(), u2_stats.as_ref()) {
                let mut tset = u2p.matched_ids();
                tset.extend(&passage.title_terms);
                if !tset.is_empty() {
                    let sc = u2s.score(u2p, &passage.title_terms);
                    pool.push(make_evidence(s, p, sc, tset.into_iter().collect(), false));
                }
            } else {
                let terms: BTreeSet<usize> = passage
                    .terms
                    .counts
                    .keys()
                    .chain(&passage.title_terms)
                    .copied()
                    .collect();
                if !terms.is_empty() {
                    pool.push(make_evidence(s, p, stats.score(passage), terms.into_iter().collect(), false));
                }
            }
        }
    }

    // Helper: lazy corpus-wide DF lookup on canonical scan when segidx didn't precompute
    // Use block-level `live_docs` & block-level `df` to match `segidx` 1:1 (preventing
    // 6KB code/log dumps split into 10 `pieces()` chunks from inflating `live_docs` by 10x
    // and defeating the `<= 10%` RM3 / TBLEX01 DF cap!).
    let total_blocks = sessions
        .iter()
        .map(|s| s.blocks.len() as u64)
        .sum::<u64>()
        .max(1);
    let live_docs = segidx_corpus
        .map(|c| c.live_docs)
        .filter(|&n| n > 0)
        .unwrap_or(total_blocks);
    let mut local_df_cache: Option<HashMap<String, u64>> = None;
    let build_local_df = |sessions: &[Session]| -> HashMap<String, u64> {
        let mut df_map: HashMap<String, u64> = HashMap::new();
        let mut per_doc: HashSet<String> = HashSet::new();
        for s in sessions {
            for blk in &s.blocks {
                per_doc.clear();
                tokenize(&blk.content, true, |tok, _| {
                    per_doc.insert(tok);
                });
                crate::text::extract_compound_ids(&blk.content, |cid, _| {
                    per_doc.insert(cid);
                });
                for tok in &per_doc {
                    *df_map.entry(tok.clone()).or_default() += 1;
                }
            }
        }
        df_map
    };

    // 2. Suppress low-score (`< 0.25x`) code-only log noise when clean prose hits exist (`U2`)
    let best_prose_score: f64 = if use_fielded {
        pool.iter()
            .filter(|e| {
                let p = &sessions[e.session].passages[e.passage];
                p.u2_terms.as_ref().is_some_and(U2PassageTerms::has_prose_hit)
                    || !p.title_terms.is_empty()
            })
            .map(|e| e.score)
            .fold(0.0, f64::max)
    } else {
        0.0
    };
    let has_clean_prose_hit = best_prose_score > 0.0;
    if use_fielded && has_clean_prose_hit {
        pool.retain(|e| {
            let s = &sessions[e.session];
            let p = &s.passages[e.passage];
            let is_code_only = p
                .u2_terms
                .as_ref()
                .is_some_and(|u2p| u2p.is_code_only_hit(&p.title_terms));
            let large_code = s.block_fields[p.block].code_chars >= 200;
            !(is_code_only && large_code && e.score < 0.25 * best_prose_score)
        });
    }

    // 3. Pure Structural Formal Governance (`!ablate.no_gov`) — run BEFORE PRF expansion
    //    so superseded/retired/rejected/explicit-other-worktree/quoted records are demoted first
    //    and never amplify stale content through RM3 / 1-hop pseudo-relevance feedback!
    let gov_active = !ablate.no_gov && !config.is_baseline();
    let mut gov_labels: HashMap<(usize, usize), String> = HashMap::new();
    let mut evaluated_blocks: HashMap<(usize, usize), f64> = HashMap::new();
    let eval_gov_block = |s_idx: usize,
                          b_idx: usize,
                          evaluated: &mut HashMap<(usize, usize), f64>,
                          labels: &mut HashMap<(usize, usize), String>|
     -> f64 {
        if !gov_active {
            return 1.0;
        }
        *evaluated.entry((s_idx, b_idx)).or_insert_with(|| {
            let s = &sessions[s_idx];
            let verdict = catalog.evaluate_block(
                &s.path,
                &s.worktree,
                &s.blocks,
                b_idx,
                &s.block_fields[b_idx],
                request.worktree.as_deref(),
                has_clean_prose_hit,
            );
            let mut parts = Vec::new();
            if let Some(lbl) = verdict.extra_label {
                parts.push(lbl);
            }
            if let Some(ptr) = verdict.inline_pointer {
                parts.push(ptr);
            }
            if !parts.is_empty() {
                labels.insert((s_idx, b_idx), parts.join("；"));
            }
            verdict.demotion_factor
        })
    };
    if gov_active {
        for e in &mut pool {
            let s_idx = e.session;
            let b_idx = sessions[s_idx].passages[e.passage].block;
            let demotion = eval_gov_block(s_idx, b_idx, &mut evaluated_blocks, &mut gov_labels);
            e.score *= demotion;
        }
    }

    // 4. Public `TBLEX01` CC-CEDICT Bilingual Bridge (explicit `TBRAIN_LEXICON_PATH` ONLY,
    //    strict pinned SHA-256 verification, fielded prose/code weighting!)
    let mut lexicon_audit: Option<LexiconAuditNote> = None;
    if !ablate.no_lexicon && !time_only && !strict {
        let selected_pair: Option<(Vec<SelectedLexiconTerm>, Option<LexiconAuditNote>)> =
            if let Some(pre) = preselected_lexicon {
                Some(pre)
            } else if let Some(lex_path) = TblexLexicon::resolve_path() {
                let mut term_df_local = vec![0u64; term_count];
                for e in &pool {
                    for &tid in &e.terms {
                        if tid < term_df_local.len() {
                            term_df_local[tid] += 1;
                        }
                    }
                }
                let (gap, unmatched_frac) =
                    detect_cross_lingual_gap(&request.query, active_terms, |t| {
                        active_terms.get(t).map_or(0, |&id| term_df_local[id])
                    });
                if gap || unmatched_frac >= 0.20 || pool.is_empty() {
                    if let Ok(lex) = TblexLexicon::load_cached(&lex_path) {
                        let (verified, permitted) = lex.verify_for_expansion();
                        if permitted {
                            let raw_cands = extract_lexicon_candidates(
                                &lex,
                                &request.query,
                                active_terms,
                                |t| active_terms.get(t).map_or(0, |&id| term_df_local[id]),
                                gap,
                            );
                            if !raw_cands.is_empty() {
                                let df_map =
                                    local_df_cache.get_or_insert_with(|| build_local_df(sessions));
                                Some(select_lexicon_expansions(
                                    &raw_cands,
                                    live_docs,
                                    |t| df_map.get(t).copied().unwrap_or(0),
                                    verified,
                                ))
                            } else {
                                None
                            }
                        } else {
                            None
                        }
                    } else {
                        None
                    }
                } else {
                    None
                }
            } else {
                None
            };

        if let Some((selected, audit_note)) = selected_pair {
            if !selected.is_empty() {
                lexicon_audit = audit_note;
                let lex_map: HashMap<&str, (f64, f64)> = selected
                    .iter()
                    .map(|s| (s.term.as_str(), (s.weight, s.idf)))
                    .collect();
                let mut pool_idx: HashMap<(usize, usize), usize> = pool
                    .iter()
                    .enumerate()
                    .map(|(i, e)| ((e.session, e.passage), i))
                    .collect();
                let avg_p = u2_stats.as_ref().map_or(stats.average, |u| u.avg_prose).max(1.0);
                let avg_c = u2_stats.as_ref().map_or(stats.average, |u| u.avg_code).max(1.0);
                let avg_q = u2_stats.as_ref().map_or(stats.average, |u| u.avg_quoted).max(1.0);
                for (s_i, s) in sessions.iter().enumerate() {
                    for (p_i, p) in s.passages.iter().enumerate() {
                        let blk = &s.blocks[p.block];
                        let end = word_end(&blk.content, p.range.1);
                        let txt = &blk.content[p.range.0..end];
                        let lex_score = if use_fielded {
                            let spans = project_field_spans(&s.block_fields[p.block].spans, (p.range.0, end));
                            let mut prose_tf: HashMap<&str, usize> = HashMap::new();
                            let mut code_tf: HashMap<&str, usize> = HashMap::new();
                            let mut quoted_tf: HashMap<&str, usize> = HashMap::new();
                            let (mut dl_p, mut dl_c, mut dl_q) = (0usize, 0usize, 0usize);
                            for sp in &spans {
                                if sp.end > txt.len() || sp.start >= sp.end {
                                    continue;
                                }
                                let sub = &txt[sp.start..sp.end];
                                let kind = sp.kind;
                                tokenize(sub, true, |tok, _| {
                                    if !stop_word(&tok) {
                                        match kind {
                                            FieldKind::Prose => dl_p += 1,
                                            FieldKind::Code => dl_c += 1,
                                            FieldKind::Quoted => dl_q += 1,
                                        }
                                    }
                                    if let Some((&k, _)) = lex_map.get_key_value(tok.as_str()) {
                                        match kind {
                                            FieldKind::Prose => *prose_tf.entry(k).or_default() += 1,
                                            FieldKind::Code => *code_tf.entry(k).or_default() += 1,
                                            FieldKind::Quoted => *quoted_tf.entry(k).or_default() += 1,
                                        }
                                    }
                                });
                            }
                            if prose_tf.is_empty() && code_tf.is_empty() && quoted_tf.is_empty() {
                                continue;
                            }
                            let p_norm = 1.5 * (0.25 + 0.75 * dl_p as f64 / avg_p);
                            let c_norm = 1.5 * (0.25 + 0.75 * dl_c as f64 / avg_c);
                            let q_norm = 1.5 * (0.25 + 0.75 * dl_q as f64 / avg_q);
                            let mut sc = 0.0f64;
                            for (&k, &(w, idf)) in &lex_map {
                                let ptf = prose_tf.get(k).copied().unwrap_or(0) as f64;
                                let ctf = code_tf.get(k).copied().unwrap_or(0) as f64;
                                let qtf = quoted_tf.get(k).copied().unwrap_or(0) as f64;
                                if ptf == 0.0 && ctf == 0.0 && qtf == 0.0 {
                                    continue;
                                }
                                let ps = if ptf > 0.0 { ptf * 2.5 / (ptf + p_norm) } else { 0.0 };
                                let cs = if ctf > 0.0 {
                                    let c_sat = (1.0 + ctf).ln();
                                    0.28 * (c_sat * 2.5 / (c_sat + c_norm))
                                } else {
                                    0.0
                                };
                                let qs = if qtf > 0.0 { 0.20 * (qtf * 2.5 / (qtf + q_norm)) } else { 0.0 };
                                sc += w * idf * (ps + cs + qs);
                            }
                            sc
                        } else {
                            let mut matched_lex: HashMap<&str, usize> = HashMap::new();
                            let mut dl = 0usize;
                            tokenize(txt, true, |tok, _| {
                                if !stop_word(&tok) {
                                    dl += 1;
                                }
                                if let Some((&k, _)) = lex_map.get_key_value(tok.as_str()) {
                                    *matched_lex.entry(k).or_default() += 1;
                                }
                            });
                            if matched_lex.is_empty() {
                                continue;
                            }
                            let norm = 1.5 * (0.25 + 0.75 * dl as f64 / stats.average.max(1.0));
                            let mut sc = 0.0f64;
                            for (k, tf) in matched_lex {
                                let (w, idf) = lex_map[k];
                                let tf_f = tf as f64;
                                sc += w * idf * tf_f * 2.5 / (tf_f + norm);
                            }
                            sc
                        };
                        if lex_score > 0.0 {
                            let demotion =
                                eval_gov_block(s_i, p.block, &mut evaluated_blocks, &mut gov_labels);
                            let weighted = lex_score * demotion;
                            if let Some(&idx) = pool_idx.get(&(s_i, p_i)) {
                                pool[idx].score += weighted;
                            } else {
                                let idx = pool.len();
                                pool.push(make_evidence(s_i, p_i, weighted, Vec::new(), true));
                                pool_idx.insert((s_i, p_i), idx);
                            }
                        }
                    }
                }
            }
        }
    }

    // 5. Bounded Prose-Gated RM3 (`!no_rm3`) & Bounded 1-Hop Bridge (`!no_1hop`)
    //    Authority-clean PRF: never use demoted stale blocks as feedback seeds when clean seeds exist!
    if !time_only
        && !strict
        && (!ablate.no_rm3 || !ablate.no_1hop)
        && total_sessions_scanned >= EXPANSION_MIN_SESSIONS
        && !pool.is_empty()
    {
        let mut seed_order: Vec<usize> = (0..pool.len()).collect();
        seed_order.sort_by(|&a, &b| pool[b].score.total_cmp(&pool[a].score));
        let seed_demotion = |idx: usize| -> f64 {
            let e = &pool[idx];
            let b_idx = sessions[e.session].passages[e.passage].block;
            evaluated_blocks.get(&(e.session, b_idx)).copied().unwrap_or(1.0)
        };
        let filter_stale_seeds = gov_active
            && !catalog.historical_audit
            && seed_order.iter().any(|&i| seed_demotion(i) >= 0.99);

        let mut passage_prose_cache: HashMap<(usize, usize), (HashMap<String, usize>, usize)> =
            HashMap::new();
        let mut get_prose = |s_i: usize, p_i: usize| -> (HashMap<String, usize>, usize) {
            passage_prose_cache
                .entry((s_i, p_i))
                .or_insert_with(|| {
                    let s = &sessions[s_i];
                    let p = &s.passages[p_i];
                    let blk = &s.blocks[p.block];
                    let end = word_end(&blk.content, p.range.1);
                    let txt = &blk.content[p.range.0..end];
                    let spans = project_field_spans(&s.block_fields[p.block].spans, (p.range.0, end));
                    extract_prose_terms(txt, &spans)
                })
                .clone()
        };

        // Component-independent authority-clean seed extraction:
        // prefer user prose seeds; fall back to assistant prose seeds ONLY when no user seed has prose.
        // Selecting seeds once BEFORE slicing `rm3_seeds` and `hop_seeds` guarantees `no_rm3` and
        // `no_1hop` ablations are 100% independent!
        let seed_cap = RM3_TOP_SEEDS.max(ONEHOP_TOP_SEEDS);
        let mut collect_seeds = |user_only: bool| -> Vec<(usize, f64, HashMap<String, usize>, usize)> {
            let mut out = Vec::with_capacity(seed_cap);
            let mut seen_blocks: HashSet<(usize, usize)> = HashSet::new();
            for &idx in &seed_order {
                if filter_stale_seeds && seed_demotion(idx) < 0.99 {
                    continue;
                }
                let e = &pool[idx];
                if user_only && !e.user {
                    continue;
                }
                let bkey = (e.session, sessions[e.session].passages[e.passage].block);
                if !seen_blocks.insert(bkey) {
                    continue;
                }
                let (tf, dl) = get_prose(e.session, e.passage);
                if tf.is_empty() {
                    continue;
                }
                out.push((e.session, e.score, tf, dl));
                if out.len() >= seed_cap {
                    break;
                }
            }
            out
        };
        let mut feedback_seeds = collect_seeds(true);
        if feedback_seeds.is_empty() {
            feedback_seeds = collect_seeds(false);
        }
        let rm3_seeds: Vec<(f64, HashMap<String, usize>, usize)> = if !ablate.no_rm3 {
            feedback_seeds
                .iter()
                .take(RM3_TOP_SEEDS)
                .map(|(_, sc, tf, dl)| (*sc, tf.clone(), *dl))
                .collect()
        } else {
            Vec::new()
        };
        let hop_seeds: Vec<(usize, f64, HashMap<String, usize>)> = if !ablate.no_1hop {
            feedback_seeds
                .iter()
                .take(ONEHOP_TOP_SEEDS)
                .map(|(s, sc, tf, _)| (*s, *sc, tf.clone()))
                .collect()
        } else {
            Vec::new()
        };

        if !rm3_seeds.is_empty() || !hop_seeds.is_empty() {
            if segidx_exp_dfs.is_none() {
                local_df_cache.get_or_insert_with(|| build_local_df(sessions));
            }
            let df_of = |t: &str| -> u64 {
                if let Some(ext) = segidx_exp_dfs {
                    if let Some(&d) = ext.get(t) {
                        return d;
                    }
                }
                local_df_cache
                    .as_ref()
                    .and_then(|m| m.get(t).copied())
                    .unwrap_or(0)
            };

            let rm3_terms = if !ablate.no_rm3 && !rm3_seeds.is_empty() {
                select_rm3_expansion_terms(&rm3_seeds, active_terms, live_docs, df_of)
            } else {
                Vec::new()
            };
            let hop_terms = if !ablate.no_1hop && !hop_seeds.is_empty() {
                select_onehop_bridge_terms(&hop_seeds, active_terms, live_docs, df_of)
            } else {
                Vec::new()
            };

            if !rm3_terms.is_empty() || !hop_terms.is_empty() {
                let mut pool_idx: HashMap<(usize, usize), usize> = pool
                    .iter()
                    .enumerate()
                    .map(|(i, e)| ((e.session, e.passage), i))
                    .collect();
                let avg_p = u2_stats.as_ref().map_or(stats.average, |u| u.avg_prose).max(1.0);

                if !rm3_terms.is_empty() {
                    let rm3_with_idf: Vec<(String, f64, f64)> = rm3_terms
                        .into_iter()
                        .map(|(t, w)| {
                            let idf = bm25_idf(live_docs, df_of(&t).max(1));
                            (t, w, idf)
                        })
                        .collect();
                    let mut new_rm3: Vec<((usize, usize), f64)> = Vec::new();
                    for (s_i, s) in sessions.iter().enumerate() {
                        for (p_i, p) in s.passages.iter().enumerate() {
                            let (tf_map, dl) = get_prose(s_i, p_i);
                            if tf_map.is_empty() {
                                continue;
                            }
                            let norm = 1.5 * (0.25 + 0.75 * dl as f64 / avg_p);
                            let mut add_sc = 0.0f64;
                            for (term, w, idf) in &rm3_with_idf {
                                if let Some(&cnt) = tf_map.get(term) {
                                    let c = cnt as f64;
                                    add_sc += w * idf * c * 2.5 / (c + norm);
                                }
                            }
                            if add_sc > 0.0 {
                                let demotion =
                                    eval_gov_block(s_i, p.block, &mut evaluated_blocks, &mut gov_labels);
                                if let Some(&idx) = pool_idx.get(&(s_i, p_i)) {
                                    let s2 = pool[idx].score + add_sc * demotion;
                                    pool[idx].score = 0.75 * pool[idx].score + 0.25 * s2;
                                } else {
                                    new_rm3.push(((s_i, p_i), 0.25 * add_sc * demotion));
                                }
                            }
                        }
                    }
                    new_rm3.sort_by(|a, b| b.1.total_cmp(&a.1));
                    for ((s_i, p_i), sc) in new_rm3.into_iter().take(16) {
                        let idx = pool.len();
                        pool.push(make_evidence(s_i, p_i, sc, Vec::new(), true));
                        pool_idx.insert((s_i, p_i), idx);
                    }
                }

                if !hop_terms.is_empty() {
                    let mut neighbors_added: HashMap<String, usize> = HashMap::new();
                    for (seed_sess, bterm, bw) in hop_terms {
                        for (s_i, s) in sessions.iter().enumerate() {
                            if s_i == seed_sess {
                                continue;
                            }
                            let cnt_for_term = neighbors_added.entry(bterm.clone()).or_default();
                            if *cnt_for_term >= ONEHOP_MAX_POSTINGS_PER_TERM {
                                break;
                            }
                            let mut best_p: Option<(usize, f64)> = None;
                            for (p_i, _) in s.passages.iter().enumerate() {
                                let (tf_map, _) = get_prose(s_i, p_i);
                                if let Some(&c) = tf_map.get(&bterm) {
                                    let sc = bw * (1.0 + (c as f64).ln());
                                    if best_p.is_none_or(|(_, prev)| sc > prev) {
                                        best_p = Some((p_i, sc));
                                    }
                                }
                            }
                            if let Some((p_i, add_sc)) = best_p {
                                *cnt_for_term += 1;
                                let blk = s.passages[p_i].block;
                                let demotion =
                                    eval_gov_block(s_i, blk, &mut evaluated_blocks, &mut gov_labels);
                                let weighted = add_sc * demotion;
                                if let Some(&idx) = pool_idx.get(&(s_i, p_i)) {
                                    pool[idx].score += weighted;
                                } else {
                                    let idx = pool.len();
                                    pool.push(make_evidence(s_i, p_i, weighted, Vec::new(), true));
                                    pool_idx.insert((s_i, p_i), idx);
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    // 5b. Populate governance labels for immediately preceding USER context blocks so `Context.rule` matches (`q06`!)
    if gov_active {
        let cand_blocks: Vec<(usize, usize)> = evaluated_blocks.keys().copied().collect();
        for (s_idx, b_idx) in cand_blocks {
            let s = &sessions[s_idx];
            if s.blocks[b_idx].role == "user" {
                continue;
            }
            if let Some(prev_idx) = s.blocks[..b_idx]
                .iter()
                .enumerate()
                .rev()
                .find(|(_, b)| b.role != NOTICE)
                .map(|(i, _)| i)
            {
                let _ = eval_gov_block(s_idx, prev_idx, &mut evaluated_blocks, &mut gov_labels);
            }
        }
    }

    // 6. Deterministic Canonical Source-ID Provenance Deduplication (`X_w^2 = X_w`, `!no_prov_dedup`)
    //    Unions matched term IDs across pieces of the same canonical `(session_id, block_id)` root
    //    so strict `mode=all` term coverage never drops distributed terms within one block!
    if !ablate.no_prov_dedup && !config.is_baseline() && pool.len() > 1 {
        let mut best_by_root: HashMap<(String, String), usize> = HashMap::new();
        let mut merged_terms: HashMap<(String, String), BTreeSet<usize>> = HashMap::new();
        let mut seen_roots = ProvenanceSet::default();
        let mut keep = vec![false; pool.len()];
        for (idx, e) in pool.iter().enumerate() {
            let s = &sessions[e.session];
            let bid = &s.blocks[s.passages[e.passage].block].block_id;
            let root = (s.entry.session_id.clone(), bid.clone());
            merged_terms
                .entry(root.clone())
                .or_default()
                .extend(e.terms.iter().copied());
            if !seen_roots.contains(&root.0, &root.1) {
                seen_roots = seen_roots.join(&ProvenanceSet::singleton(root.0.clone(), root.1.clone()));
                best_by_root.insert(root, idx);
                keep[idx] = true;
            } else if let Some(prev_idx) = best_by_root.get(&root).copied() {
                if pool[idx].score > pool[prev_idx].score
                    || (pool[idx].score == pool[prev_idx].score
                        && pool[idx].passage < pool[prev_idx].passage)
                {
                    keep[prev_idx] = false;
                    keep[idx] = true;
                    best_by_root.insert(root, idx);
                }
            }
        }
        for (root, keep_idx) in best_by_root {
            if let Some(tset) = merged_terms.remove(&root) {
                pool[keep_idx].terms = tset.into_iter().collect();
            }
        }
        let mut i = 0usize;
        pool.retain(|_| {
            let k = keep[i];
            i += 1;
            k
        });
    }

    let message = |e: &Evidence| (e.session, sessions[e.session].passages[e.passage].block);
    let found = |pool: &[Evidence], user: bool| {
        pool.iter()
            .filter(|e| e.user == user && (!e.terms.is_empty() || e.from_expansion))
            .map(message)
            .collect::<HashSet<_>>()
    };
    let top = |user: bool| pool.iter().filter(|e| e.user == user).map(|e| e.score).fold(0.0, f64::max);
    let (top_user, top_assistant) = (top(true), top(false));
    for e in pool.iter_mut().filter(|e| e.in_window) {
        e.score += TIME_PRIOR * if e.user { top_user } else { top_assistant };
    }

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

    // 7. Hardened `T5` Optional `R1`-Strict Vector Fallback Gate (`G_V = Deficit && !AuthorityFailure`)
    let text_sessions: HashSet<usize> = pool.iter().map(|e| e.session).collect();
    let present_term_ids: HashSet<usize> = pool.iter().flat_map(|e| e.terms.iter().copied()).collect();
    let total_q_idf: f64 = stats.idf.iter().sum::<f64>().max(1e-9);
    let single_window_cov: f64 = pool
        .iter()
        .map(|e| {
            e.terms
                .iter()
                .map(|&id| stats.idf.get(id).copied().unwrap_or(0.0))
                .sum::<f64>()
                / total_q_idf
        })
        .fold(0.0, f64::max);
    let hit_rule_labels: Vec<Option<&str>> = if ablate.no_gov {
        Vec::new()
    } else {
        pool.iter()
            .map(|e| {
                let s = &sessions[e.session];
                let b_idx = s.passages[e.passage].block;
                let bid = &s.blocks[b_idx].block_id;
                notes
                    .get(&(s.path.clone(), bid.clone()))
                    .map(|n| n.label.as_str())
                    .or_else(|| gov_labels.get(&(e.session, b_idx)).map(String::as_str))
            })
            .collect()
    };
    let has_structural_filter = has_date_filter || request.role != "all";
    let lexicon_resolved = lexicon_audit.is_some() && !pool.is_empty();
    let (gate_active_rules, gate_retired_rules): (&[_], &[_]) = if ablate.no_gov {
        (&[], &[])
    } else {
        (&meta.rules, &meta.retired_rules)
    };

    let vec_gate = evaluate_vector_gate(
        &request.vector,
        time_only,
        strict,
        config.t5_vector_gate,
        &request.query,
        active_terms,
        &present_term_ids,
        gate_active_rules,
        gate_retired_rules,
        &hit_rule_labels,
        !pool.is_empty(),
        has_structural_filter,
        single_window_cov,
        lexicon_resolved,
    );
    let (mut vector, meaning) = match vec_gate.reason.filter(|_| vec_gate.should_trigger) {
        Some(reason) => {
            let (note, places) = by_meaning(store, request, reason, sessions, &pool.iter().map(message).collect());
            (Some(note), places)
        }
        None => (None, Vec::new()),
    };

    // Sessions of that time without any of the words
    let mut by_time = Vec::new();
    for (s, session) in sessions.iter().enumerate().filter(|(s, _)| !strict && !text_sessions.contains(s)) {
        let is_user = |p: &Passage| session.blocks[p.block].role == "user";
        let inside: Vec<usize> = (0..session.passages.len()).filter(|&p| session.passages[p].in_window).collect();
        let mut own: Vec<usize> = inside.iter().copied().filter(|&p| is_user(&session.passages[p])).collect();
        if own.is_empty() {
            own = inside.into_iter().take(1).collect();
        }
        own.truncate(if time_only { usize::MAX } else { 1 });
        by_time.extend(own.into_iter().map(|p| make_evidence(s, p, TIME_PRIOR * top_user, Vec::new(), false)));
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
        sessions_in_window: pool
            .iter()
            .filter(|e| (!e.terms.is_empty() || e.from_expansion) && e.in_window)
            .map(|e| e.session)
            .collect::<HashSet<_>>()
            .len(),
        listed_by_time_only,
    });

    let view = View {
        sessions,
        notes,
        gov_labels: &gov_labels,
        gov_active,
        no_gov: ablate.no_gov,
        clock,
        role: &request.role,
        stats,
        u2_stats: u2_stats.as_ref(),
    };

    // 8. Dual-Channel Page Packing (`75/25`, adaptive `60/40`, strict `<= 25%` / `<= 4,000`-char `T5` cap)
    //    Hard `14,400`-byte serialized JSON ceiling (`SEARCH_JSON_BUDGET`) — never expanded by `snippet_chars`!
    let matching: HashSet<usize> = pool.iter().map(|e| e.session).collect();
    let budget = SEARCH_JSON_BUDGET;
    let waiting = matching.len().saturating_sub(limit).min(3);
    let envelope = 420
        + 170 * waiting
        + time_window.as_ref().map_or(0, json_len)
        + vector.as_ref().map_or(0, json_len)
        + lexicon_audit.as_ref().map_or(0, json_len);
    let page_number = request.page.max(1);
    let limit = if partial { limit.min(5) } else { limit };
    let assistant_intent = u2_query.is_some_and(|u| u.assistant_intent);
    let clean_assistant_cap = if request.snippet_chars == 1200 {
        CLEAN_ASSISTANT_EXCERPT_CAP
    } else {
        snippet
    };

    let mut seen: HashSet<usize> = HashSet::new();
    let mut hits = Vec::new();
    for number in 1..=page_number {
        let initial_page_budget = budget.saturating_sub(envelope);
        let mut page = Page { view: &view, left: initial_page_budget, hits: Vec::new() };
        let spare = if number > 1 || meaning.is_empty() {
            0
        } else {
            compute_fallback_byte_cap(initial_page_budget, initial_page_budget, 0)
        };
        page.left = page.left.saturating_sub(spare);
        fill_page(
            &mut page,
            &mut pool,
            &seen,
            limit,
            per_session,
            snippet,
            use_fielded,
            assistant_intent,
            top_user,
            top_assistant,
            clean_assistant_cap,
        );
        if spare > 0 {
            // Strict `<= 25%` byte cap AND `<= 4,000`-char cap (never lets unused lexical budget spill!)
            let fallback_byte_budget = compute_fallback_byte_cap(initial_page_budget, page.left, spare);
            let saved_left = page.left;
            page.left = fallback_byte_budget;
            let fresh: Vec<_> = meaning
                .iter()
                .copied()
                .filter(|&(s, p)| !pool.iter().any(|e| message(e) == (s, sessions[s].passages[p].block)))
                .collect();
            let cap = page.shared_cap(&fresh, page.left, snippet).min(MAX_FALLBACK_CHARS);
            let mut chars_used = 0usize;
            for (s, p) in fresh {
                let rem_chars = MAX_FALLBACK_CHARS.saturating_sub(chars_used);
                if rem_chars < MIN_EXCERPT {
                    break;
                }
                let eff_cap = cap.min(rem_chars);
                if page.add(s, p, eff_cap, true) {
                    if let Some((_, h)) = page.hits.iter().rev().find(|(si, _)| *si == s) {
                        if let Some(w) = h.windows.last() {
                            chars_used += w.excerpt.chars().count();
                        }
                    }
                    vector.as_mut().expect("noted").added += 1;
                }
            }
            let spent_fallback = fallback_byte_budget.saturating_sub(page.left);
            page.left = saved_left.saturating_add(spare).saturating_sub(spent_fallback);
        }
        seen.extend(page.hits.iter().map(|(s, _)| *s));
        let done: HashSet<_> = pool.iter().filter(|e| e.shown).map(message).collect();
        pool.iter_mut().filter(|e| done.contains(&message(e))).for_each(|e| e.shown = true);
        hits = page.hits.into_iter().map(|(_, hit)| hit).collect();
        if hits.is_empty() {
            break;
        }
    }

    // 9. Intra-Session Chronological `block_id` Ordering After Selection (`!no_intra_chrono`)
    //    Ensures `U1` ALWAYS precedes `A1` ALWAYS precedes `U2` within the same session (while
    //    keeping `by_meaning` windows strictly after lexical windows!).
    if !ablate.no_intra_chrono && !config.is_baseline() {
        for hit in &mut hits {
            if hit.windows.len() > 1 {
                hit.windows.sort_by(|a, b| {
                    a.by_meaning
                        .cmp(&b.by_meaning)
                        .then_with(|| block_id_sort_key(&a.block_id).cmp(&block_id_sort_key(&b.block_id)))
                });
            }
        }
    }

    let count = |user: bool| {
        let all = found(&pool, user);
        let done: HashSet<_> = pool
            .iter()
            .filter(|e| e.shown && e.user == user && (!e.terms.is_empty() || e.from_expansion))
            .map(message)
            .collect();
        Count { matched: all.len(), shown: done.len() }
    };
    let (user_messages, assistant_messages) = (count(true), count(false));
    let has_more = !partial && pool.iter().any(|e| !e.shown);
    let unexpanded_sessions = unexpanded(&pool, &seen, sessions, active_terms, words);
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
        lexicon: lexicon_audit,
    };
    let serialized_len = |res: &SearchResult| serde_json::to_vec(res).map_or(0, |v| v.len());
    while serialized_len(&result) > budget && result.unexpanded_sessions.pop().is_some() {}
    // Unconditional final serialized `SEARCH_JSON_BUDGET` (`14,400`-byte) ceiling guarantee:
    let mut trimmed_any = false;
    loop {
        let cur_bytes = serialized_len(&result);
        if cur_bytes <= budget {
            break;
        }
        let target = if !result.partial_hits.is_empty() {
            &mut result.partial_hits
        } else if !result.hits.is_empty() {
            &mut result.hits
        } else {
            break;
        };
        if target.len() > 1 || target.last().is_some_and(|h| h.windows.len() > 1) {
            if let Some(last_hit) = target.last_mut() {
                last_hit.windows.pop();
                if last_hit.windows.is_empty() {
                    target.pop();
                }
                trimmed_any = true;
            }
        } else if let Some(only_hit) = target.first_mut() {
            if let Some(only_win) = only_hit.windows.first_mut() {
                let chars = only_win.excerpt.chars().count();
                if chars <= 32 {
                    break;
                }
                let over = cur_bytes.saturating_sub(budget);
                let cut = (over / 2).max(16);
                let keep = chars.saturating_sub(cut).max(32);
                only_win.excerpt = only_win.excerpt.chars().take(keep).collect();
                only_win.truncated = true;
                trimmed_any = true;
            } else {
                break;
            }
        } else {
            break;
        }
    }
    if trimmed_any && !partial {
        result.has_more = true;
    }
    Ok(result)
}

fn today_str(clock: &Clock) -> String {
    clock.today.to_string()
}

/// Matching sessions no page has shown yet, best first.
fn unexpanded(
    pool: &[Evidence],
    seen: &HashSet<usize>,
    sessions: &[Session],
    query_terms: &HashMap<String, usize>,
    words: &str,
) -> Vec<UnexpandedSession> {
    let mut typed = vec![String::new(); query_terms.len()];
    tokenize(words, false, |term, pos| {
        if let Some(&id) = query_terms.get(&term) {
            if typed.get(id).is_some_and(String::is_empty) {
                let rest = words[pos..].chars();
                typed[id] = if term.starts_with(is_cjk) {
                    rest.take(term.chars().count()).collect()
                } else {
                    rest.take_while(char::is_ascii_alphanumeric).take(24).collect()
                };
            }
        }
    });
    for (term, &id) in query_terms {
        if typed.get(id).is_some_and(String::is_empty) {
            typed[id] = term.clone();
        }
    }
    let mut best: HashMap<usize, (f64, BTreeSet<usize>)> = HashMap::new();
    for e in pool.iter().filter(|e| !seen.contains(&e.session)) {
        let row = best.entry(e.session).or_insert((f64::NEG_INFINITY, BTreeSet::new()));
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
            matched_terms: terms
                .into_iter()
                .filter_map(|t| typed.get(t).cloned())
                .take(3)
                .collect(),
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
    if let Some(lex) = &result.lexicon {
        out.push_str(&render_lexicon_note(lex));
    }
    if let Some(v) = &result.vector {
        let what = if v.used { format!("另按意思找到 {} 条（标 [按意思]，不含查询词）", v.added) } else { "没有按意思补充".into() };
        out.push_str(&format!("{what}{}\n", v.note.as_deref().map(|n| format!("：{n}")).unwrap_or_default()));
    }
    let gov_badges = !crate::r1_hooks::R2Ablations::from_env().no_gov;
    let speaker = |role: &str| if role == "user" { "[USER]" } else { "[ASSISTANT]" };
    for hit in result.hits.iter().chain(&result.partial_hits) {
        let header_badge = (gov_badges
            && !hit.windows.is_empty()
            && hit.windows.iter().all(|w| {
                w.rule
                    .as_deref()
                    .and_then(r2_unified::stale_session_header_badge)
                    .is_some()
            }))
        .then(|| {
            hit.windows[0]
                .rule
                .as_deref()
                .and_then(r2_unified::stale_session_header_badge)
        })
        .flatten();
        if let Some(badge) = header_badge {
            out.push_str(&format!("\n## {} {badge} {}\n{}\n", hit.date, hit.title, hit.path));
        } else {
            out.push_str(&format!("\n## {} {}\n{}\n", hit.date, hit.title, hit.path));
        }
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
            u2_terms: None,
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
            u2_terms: None,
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
    fn r2_intra_session_chronological_ordering_places_u1_before_u2() {
        let tmp = tempfile::tempdir().unwrap();
        let store = ProjectStore::new(tmp.path(), "chr", "Chr");
        let t1 = parse_flexible_timestamp("2026-06-01T10:00:00Z").unwrap();
        let t2 = parse_flexible_timestamp("2026-06-01T10:04:00Z").unwrap();
        // U2 repeats "batch_limit" 4 times so raw BM25 ranks U2 above U1; intra-session sort MUST
        // render U1 strictly before U2!
        store.append_message("codex", "s1", "user", "初定 batch_limit 为 96。", t1).unwrap();
        store
            .append_message(
                "codex",
                "s1",
                "user",
                "更正：batch_limit batch_limit batch_limit batch_limit 最终改为 24。",
                t2,
            )
            .unwrap();
        let r = search_memory(
            &store,
            &SearchRequest {
                query: "batch_limit".into(),
                vector: "off".into(),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(r.hits.len(), 1);
        let ids: Vec<&str> = r.hits[0].windows.iter().map(|w| w.block_id.as_str()).collect();
        assert_eq!(ids, vec!["U1", "U2"], "U1 must precede U2 chronologically");
    }

    #[test]
    fn r2_t5_vector_gate_blocks_authority_failure_on_retired_rule() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::Arc;
        struct CountEmb(AtomicUsize);
        impl vector::Embed for CountEmb {
            fn embed(&self, texts: &[String]) -> Result<Vec<Vec<f32>>> {
                self.0.fetch_add(1, Ordering::SeqCst);
                Ok(texts.iter().map(|_| vec![1.0, 0.0]).collect())
            }
            fn model(&self) -> &str {
                "count-test"
            }
        }
        let tmp = tempfile::tempdir().unwrap();
        let store = ProjectStore::new(tmp.path(), "auth", "Auth");
        let t1 = parse_flexible_timestamp("2026-06-01T10:00:00Z").unwrap();
        store.append_message("codex", "s1", "user", "不要调用第三方接口", t1).unwrap();
        let mut meta = store.load_index_meta().unwrap();
        let path = meta.sessions[0].raw_rel_path.clone();
        meta.retired_rules.push(crate::storage::RetiredRule {
            id: "R1".into(),
            text: "禁止外部接口".into(),
            source_ref: format!("{path}#U1"),
            retired_at: "2026-06-02T10:00:00Z".into(),
            version: 1,
            ..Default::default()
        });
        store.write_index_and_meta(&meta).unwrap();

        let emb = Arc::new(CountEmb(AtomicUsize::new(0)));
        let r = search_memory(
            &store,
            &SearchRequest {
                query: "外部接口".into(),
                vector: "auto".into(),
                embedder: Some(EmbedderRef(emb.clone())),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(r.vector.is_none(), "vector fallback MUST NOT fire on retired-rule authority failure");
        assert_eq!(emb.0.load(Ordering::SeqCst), 0);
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

    #[test]
    fn authority_clean_prf_never_expands_from_superseded_stale_seed() {
        let tmp = tempfile::tempdir().unwrap();
        let store = ProjectStore::new(tmp.path(), "prf", "PRF");
        // Seed 6 background noise sessions sharing an unrelated rare term `chronicle_audit`
        for i in 0..8 {
            let ts = parse_flexible_timestamp(&format!("2026-07-0{}T10:00:00Z", i + 1)).unwrap();
            let noise = format!(
                "Routine chronicle_audit snapshot #{i} without module policy change:\n```log\n{}\n```",
                "WARN telemetry_worker heartbeat ok\n".repeat(40)
            );
            store.append_message("codex", &format!("noise_{i}"), "user", &noise, ts).unwrap();
        }
        // Old superseded rule mentions BOTH target module `alpha_gate` AND `chronicle_audit`
        let t_old = parse_flexible_timestamp("2026-08-01T10:00:00Z").unwrap();
        store
            .append_message(
                "codex",
                "s_old",
                "user",
                "Old 900 policy: alpha_gate timeout must stay 900 during chronicle_audit checks.",
                t_old,
            )
            .unwrap();
        // New active superseding rule only mentions `alpha_gate` -> 150
        let t_new = parse_flexible_timestamp("2026-09-01T10:00:00Z").unwrap();
        store
            .append_message(
                "codex",
                "s_new",
                "user",
                "New 150 policy: alpha_gate timeout switched to 150.",
                t_new,
            )
            .unwrap();

        let mut meta = store.load_index_meta().unwrap();
        let old_path = meta
            .sessions
            .iter()
            .find(|s| s.title.contains("900"))
            .unwrap()
            .raw_rel_path
            .clone();
        let new_path = meta
            .sessions
            .iter()
            .find(|s| s.title.contains("150"))
            .unwrap()
            .raw_rel_path
            .clone();
        meta.retired_rules.push(crate::storage::RetiredRule {
            id: "R1".into(),
            text: "alpha_gate old timeout".into(),
            source_ref: format!("{old_path}#U1"),
            retired_at: "2026-09-01T10:00:00Z".into(),
            superseded_by: Some("R1".into()),
            version: 1,
            ..Default::default()
        });
        meta.rules.push(crate::storage::LongTermRule {
            id: "R1".into(),
            text: "alpha_gate active timeout".into(),
            source_ref: format!("{new_path}#U1"),
            updated_at: "2026-09-01".into(),
            version: 2,
            quote: Some("alpha_gate timeout switched to 150".into()),
            ..Default::default()
        });
        store.write_index_and_meta(&meta).unwrap();

        let res = search_memory(
            &store,
            &SearchRequest {
                query: "alpha_gate active timeout".into(),
                vector: "off".into(),
                ..Default::default()
            },
        )
        .unwrap();
        // Only the 2 alpha_gate sessions should return — RM3 must NOT expand `chronicle_audit`
        // from the superseded R1 v1 seed into unrelated noise logs!
        assert_eq!(res.hits.len(), 2, "unexpected noise hits: {:?}", res.hits.iter().map(|h| &h.title).collect::<Vec<_>>());
        assert!(res.hits[0].windows[0].excerpt.contains("150"));
    }

    #[test]
    fn hard_14400_byte_ceiling_holds_even_with_large_snippet_chars() {
        let tmp = tempfile::tempdir().unwrap();
        let store = ProjectStore::new(tmp.path(), "cap", "Cap");
        let t = parse_flexible_timestamp("2026-08-01T10:00:00Z").unwrap();
        let huge = format!("needle_budget_cap {}", "payload chunk repeated text ".repeat(700));
        for i in 0..4 {
            store
                .append_message("codex", &format!("s{i}"), "user", &huge, t)
                .unwrap();
        }
        let r = search_memory(
            &store,
            &SearchRequest {
                query: "needle_budget_cap".into(),
                snippet_chars: 12_000,
                ..Default::default()
            },
        )
        .unwrap();
        let bytes = serde_json::to_vec(&r).unwrap().len();
        assert!(
            bytes <= SEARCH_JSON_BUDGET,
            "serialized result ({bytes} B) exceeded hard {SEARCH_JSON_BUDGET}-B ceiling"
        );
        assert!(!r.hits.is_empty());
    }

    #[test]
    fn no_rm3_is_independent_of_onehop_seed_selection() {
        let tmp = tempfile::tempdir().unwrap();
        let store = ProjectStore::new(tmp.path(), "indep", "Indep");
        // Seed 6 background sessions so EXPANSION_MIN_SESSIONS is met
        for i in 0..6 {
            let ts = parse_flexible_timestamp(&format!("2026-09-0{}T10:00:00Z", i + 1)).unwrap();
            store
                .append_message(
                    "codex",
                    &format!("bg_{i}"),
                    "user",
                    &format!("Routine status update number {i} without special keywords."),
                    ts,
                )
                .unwrap();
        }
        // Session s_user has BOTH query term `anchor_topic` AND rare bridge term `zephyr_user_xyz`
        let t1 = parse_flexible_timestamp("2026-09-10T10:00:00Z").unwrap();
        store
            .append_message(
                "codex",
                "s_user",
                "user",
                "anchor_topic depends on zephyr_user_xyz configuration.",
                t1,
            )
            .unwrap();
        // Session s_asst has an assistant reply with `anchor_topic` AND disjoint rare assistant-only term `quartz_asst_qqq`
        let t2 = parse_flexible_timestamp("2026-09-11T10:00:00Z").unwrap();
        store
            .append_message("codex", "s_asst", "user", "Let us check.", t2)
            .unwrap();
        store
            .append_message(
                "codex",
                "s_asst",
                "assistant",
                "anchor_topic anchor_topic anchor_topic mentions quartz_asst_qqq.",
                t2,
            )
            .unwrap();
        // Two neighbor sessions: one linked to `zephyr_user_xyz`, one linked to `quartz_asst_qqq`
        let t3 = parse_flexible_timestamp("2026-09-12T10:00:00Z").unwrap();
        store
            .append_message(
                "codex",
                "s_hop_user",
                "user",
                "Details for zephyr_user_xyz: final port is 7741.",
                t3,
            )
            .unwrap();
        let t4 = parse_flexible_timestamp("2026-09-13T10:00:00Z").unwrap();
        store
            .append_message(
                "codex",
                "s_hop_asst",
                "user",
                "Details for quartz_asst_qqq: noise port 9999.",
                t4,
            )
            .unwrap();

        // Run with `no_rm3` ONLY (1-hop active): assistant seed MUST NOT sneak into hop_seeds
        // just because `rm3_seeds` is empty!
        let mut cfg = SearchTrackConfig {
            segidx: SegIdxMode::Off,
            use_bm25f_fielded: true,
            ..Default::default()
        };
        cfg.ablate.no_rm3 = true;
        let r = search_memory_with_config(
            &store,
            &SearchRequest {
                query: "anchor_topic".into(),
                ..Default::default()
            },
            cfg,
        )
        .unwrap();

        let all_excerpts: Vec<&str> = r
            .hits
            .iter()
            .flat_map(|h| h.windows.iter().map(|w| w.excerpt.as_str()))
            .collect();
        assert!(
            all_excerpts.iter().any(|e| e.contains("7741")),
            "1-hop from user seed should retrieve bridge_user_xyz neighbor: {all_excerpts:?}"
        );
        assert!(
            !all_excerpts.iter().any(|e| e.contains("9999")),
            "no_rm3 must NOT admit assistant seed into 1-hop when clean user seeds exist: {all_excerpts:?}"
        );
    }

    #[test]
    fn no_gov_preserves_assistant_context_on_short_user_rejection() {
        let tmp = tempfile::tempdir().unwrap();
        let store = ProjectStore::new(tmp.path(), "nogov", "NoGov");
        let t = parse_flexible_timestamp("2026-09-20T10:00:00Z").unwrap();
        store
            .append_message("codex", "s1", "user", "Give me a port suggestion.", t)
            .unwrap();
        store
            .append_message("codex", "s1", "assistant", "How about port 8888 for relay_ctx?", t)
            .unwrap();
        store
            .append_message("codex", "s1", "user", "别用 relay_ctx", t)
            .unwrap();

        let mut cfg = SearchTrackConfig {
            use_bm25f_fielded: true,
            ..Default::default()
        };
        cfg.ablate.no_gov = true;
        let r = search_memory_with_config(
            &store,
            &SearchRequest {
                query: "relay_ctx".into(),
                ..Default::default()
            },
            cfg,
        )
        .unwrap();

        let u2 = r
            .hits
            .iter()
            .flat_map(|h| &h.windows)
            .find(|w| w.block_id == "U2")
            .expect("U2 present");
        assert!(
            u2.context.is_some(),
            "no_gov must NOT suppress preceding assistant context on short user message"
        );
    }

    #[test]
    fn no_gov_disables_quote_promotion_rule_labels_and_vector_authority_checks() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::Arc;

        struct CountEmb(AtomicUsize);
        impl vector::Embed for CountEmb {
            fn embed(&self, _texts: &[String]) -> Result<Vec<Vec<f32>>> {
                self.0.fetch_add(1, Ordering::SeqCst);
                anyhow::bail!("probe-embed-invoked")
            }
            fn model(&self) -> &str {
                "count-nogov-test"
            }
        }

        // Part A: Phrase-driven quote promotion + formal rule labels/context labels disabled under `no_gov`
        let tmp = tempfile::tempdir().unwrap();
        let store = ProjectStore::new(tmp.path(), "ng_full", "NoGovFull");
        let t1 = parse_flexible_timestamp("2026-10-01T10:00:00Z").unwrap();
        let t2 = parse_flexible_timestamp("2026-10-02T10:00:00Z").unwrap();
        // Session s_quote has 2 occurrences of `zeta_quote_token` strictly inside a `>` blockquote
        // preceded by explicit adoption prose ("下面这条严格照做：").
        store
            .append_message(
                "codex",
                "s_quote",
                "user",
                "下面这条严格照做：\n> zeta_quote_token 端口 9441，zeta_quote_token 必须保持。",
                t1,
            )
            .unwrap();
        store
            .append_message(
                "codex",
                "s_quote",
                "assistant",
                "收到，确认 amber_ctx_probe 端口 9441。",
                t1,
            )
            .unwrap();
        // Session s_prose has 1 occurrence of `zeta_quote_token` in direct prose.
        store
            .append_message(
                "codex",
                "s_prose",
                "user",
                "普通记录：zeta_quote_token 端口 8080。",
                t2,
            )
            .unwrap();

        let mut meta = store.load_index_meta().unwrap();
        let quote_path = meta
            .sessions
            .iter()
            .find(|s| s.title.contains("照做"))
            .unwrap()
            .raw_rel_path
            .clone();
        let prose_path = meta
            .sessions
            .iter()
            .find(|s| s.title.contains("8080"))
            .unwrap()
            .raw_rel_path
            .clone();
        meta.rules.push(crate::storage::LongTermRule {
            id: "R1".into(),
            text: "zeta_quote_token 规则".into(),
            source_ref: format!("{quote_path}#U1"),
            updated_at: "2026-10-01".into(),
            version: 1,
            ..Default::default()
        });
        meta.retired_rules.push(crate::storage::RetiredRule {
            id: "R2".into(),
            text: "旧 zeta_quote_token 规则".into(),
            source_ref: format!("{prose_path}#U1"),
            retired_at: "2026-10-03T10:00:00Z".into(),
            version: 1,
            ..Default::default()
        });
        store.write_index_and_meta(&meta).unwrap();

        // With governance active: quote is promoted to Prose (2 hits) + R2 rule labels are visible.
        let gov_cfg = SearchTrackConfig {
            use_bm25f_fielded: true,
            ..Default::default()
        };
        let r_gov = search_memory_with_config(
            &store,
            &SearchRequest {
                query: "zeta_quote_token".into(),
                ..Default::default()
            },
            gov_cfg,
        )
        .unwrap();
        assert!(r_gov.hits[0].windows[0].excerpt.contains("9441"));
        assert!(
            r_gov
                .hits
                .iter()
                .flat_map(|h| &h.windows)
                .any(|w| w.rule.is_some()),
            "governance active must emit formal rule labels"
        );

        // With `no_gov = true`: quote stays Quoted (0.20x) so direct prose `8080` outranks `9441`,
        // AND every window + context rule label is None (no badges in rendered text)!
        let mut no_gov_cfg = SearchTrackConfig {
            use_bm25f_fielded: true,
            ..Default::default()
        };
        no_gov_cfg.ablate.no_gov = true;
        let r_nogov = search_memory_with_config(
            &store,
            &SearchRequest {
                query: "zeta_quote_token".into(),
                ..Default::default()
            },
            no_gov_cfg,
        )
        .unwrap();
        assert!(
            r_nogov.hits[0].windows[0].excerpt.contains("8080"),
            "no_gov must NOT promote blockquote to prose (direct prose should outrank quoted 0.20x): {:?}",
            r_nogov.hits.iter().map(|h| &h.windows[0].excerpt).collect::<Vec<_>>()
        );
        for h in &r_nogov.hits {
            for w in &h.windows {
                assert!(
                    w.rule.is_none(),
                    "no_gov must NOT emit window rule label: {:?}",
                    w.rule
                );
                if let Some(c) = &w.context {
                    assert!(
                        c.rule.is_none(),
                        "no_gov must NOT emit context rule label: {:?}",
                        c.rule
                    );
                }
            }
        }
        let rendered = render_text(&r_nogov);
        assert!(
            !rendered.contains("[规则") && !rendered.contains("[已撤销]"),
            "no_gov rendered text must have zero rule labels/badges:\n{rendered}"
        );

        // Context rule label on assistant turn pointing back to R1-backed U1 must be present
        // when gov is active and None when `no_gov` is active!
        let r_ctx_gov = search_memory_with_config(
            &store,
            &SearchRequest {
                query: "amber_ctx_probe".into(),
                ..Default::default()
            },
            gov_cfg,
        )
        .unwrap();
        assert!(
            r_ctx_gov.hits[0].windows[0]
                .context
                .as_ref()
                .and_then(|c| c.rule.as_deref())
                .is_some_and(|r| r.contains("R1")),
            "gov active must attach R1 label on preceding user context"
        );
        let r_ctx_nogov = search_memory_with_config(
            &store,
            &SearchRequest {
                query: "amber_ctx_probe".into(),
                ..Default::default()
            },
            no_gov_cfg,
        )
        .unwrap();
        assert!(
            r_ctx_nogov.hits[0].windows[0]
                .context
                .as_ref()
                .is_some_and(|c| c.rule.is_none()),
            "no_gov must suppress formal rule label on preceding user context"
        );

        // Part B: Vector authority-failure rule checks skipped under `no_gov`
        let tmp_vec = tempfile::tempdir().unwrap();
        let store_vec = ProjectStore::new(tmp_vec.path(), "ng_vec", "NoGovVec");
        store_vec
            .append_message("codex", "s1", "user", "不要调用第三方服务", t1)
            .unwrap();
        let mut meta_v = store_vec.load_index_meta().unwrap();
        let p_v = meta_v.sessions[0].raw_rel_path.clone();
        meta_v.retired_rules.push(crate::storage::RetiredRule {
            id: "R1".into(),
            text: "禁止外部接口".into(),
            source_ref: format!("{p_v}#U1"),
            retired_at: "2026-10-02T10:00:00Z".into(),
            version: 1,
            ..Default::default()
        });
        store_vec.write_index_and_meta(&meta_v).unwrap();

        let emb_gov = Arc::new(CountEmb(AtomicUsize::new(0)));
        let r_vec_gov = search_memory_with_config(
            &store_vec,
            &SearchRequest {
                query: "外部接口".into(),
                vector: "auto".into(),
                embedder: Some(EmbedderRef(emb_gov.clone())),
                ..Default::default()
            },
            gov_cfg,
        )
        .unwrap();
        assert!(
            r_vec_gov.vector.is_none() && emb_gov.0.load(Ordering::SeqCst) == 0,
            "governance active must block vector fallback on retired-rule authority failure"
        );

        let emb = Arc::new(CountEmb(AtomicUsize::new(0)));
        let r_vec_nogov = search_memory_with_config(
            &store_vec,
            &SearchRequest {
                query: "外部接口".into(),
                vector: "auto".into(),
                embedder: Some(EmbedderRef(emb.clone())),
                ..Default::default()
            },
            no_gov_cfg,
        )
        .unwrap();
        assert!(
            r_vec_nogov.vector.is_some() && emb.0.load(Ordering::SeqCst) > 0,
            "no_gov must skip retired-rule vector authority checks so fallback triggers normally"
        );
    }
}
