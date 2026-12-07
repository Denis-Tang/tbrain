use crate::storage::{
    is_safe_relative_path, parse_session_markdown, transcript_layout, LongTermRule, MessageBlock,
    PendingChange, ProjectStore, RetiredRule, SessionFact, SessionIndexEntry,
};
use anyhow::{anyhow, bail, Result};
use chrono::NaiveDate;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::fs;

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ListRequest {
    pub since: Option<String>,
    pub until: Option<String>,
    pub with_preview: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ListResult {
    pub sessions: Vec<SessionInfo>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionInfo {
    pub session_id: String,
    pub path: String,
    pub pruned_path: Option<String>,
    pub date: String,
    pub event_at: Option<String>,
    pub title: String,
    pub host: String,
    pub total_blocks: usize,
    pub user_blocks: usize,
    pub assistant_blocks: usize,
    pub raw_bytes: usize,
    pub user_bytes: usize,
    pub dreamed_at: Option<String>,
    pub facts_count: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub key_facts: Vec<SessionFact>,
    pub entities: Vec<String>,
    pub user_preview: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct SearchRequest {
    pub query: String,
    pub mode: String,
    pub role: String,
    pub view: String,
    pub since: Option<String>,
    pub until: Option<String>,
    pub limit: usize,
    pub max_windows: usize,
    pub snippet_chars: usize,
    pub include_facts: bool,
}

impl Default for SearchRequest {
    fn default() -> Self {
        Self {
            query: String::new(),
            mode: "any".into(),
            role: "all".into(),
            view: "auto".into(),
            since: None,
            until: None,
            limit: 12,
            max_windows: 3,
            snippet_chars: 1200,
            include_facts: true,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SearchResult {
    pub hits: Vec<SearchHit>,
    pub matched_facts: Vec<SessionFact>,
    pub matched_rules: Vec<LongTermRule>,
    pub matched_pending: Vec<PendingChange>,
    pub total_sessions_scanned: usize,
    pub total_matching_sessions: usize,
    pub truncated_hits: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SearchHit {
    pub session_id: String,
    pub title: String,
    pub date: String,
    pub event_at: Option<String>,
    pub path: String,
    pub view_used: String,
    pub score: f64,
    pub windows: Vec<SearchWindow>,
    pub matched_facts: Vec<SessionFact>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SearchWindow {
    pub block_id: String,
    pub role: String,
    pub speaker_tag: String,
    pub timestamp: String,
    pub start_line: usize,
    pub end_line: usize,
    pub score: f64,
    pub excerpt: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ReadRequest {
    pub target: String,
    pub role: String,
    pub view: String,
    pub start: usize,
    pub limit: usize,
    pub around_line: Option<usize>,
    pub around_block: Option<String>,
    pub max_chars: usize,
    /// Unicode character offset within the starting line when resuming a partial line.
    pub start_char: usize,
}

impl Default for ReadRequest {
    fn default() -> Self {
        Self {
            target: String::new(),
            role: "all".into(),
            view: "auto".into(),
            start: 1,
            limit: 200,
            around_line: None,
            around_block: None,
            max_chars: 14_000,
            start_char: 0,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReadResult {
    pub target: String,
    pub resolved_path: String,
    pub view_used: String,
    pub role_filter: String,
    pub session_date: Option<String>,
    pub title: String,
    pub start: usize,
    pub end: usize,
    pub total_lines: usize,
    pub returned_chars: usize,
    pub total_chars: usize,
    pub truncated: bool,
    pub truncated_reason: Option<String>,
    pub next_start: Option<usize>,
    #[serde(default)]
    pub next_start_char: Option<usize>,
    pub content: String,
}

fn date_range(
    since: Option<&str>,
    until: Option<&str>,
) -> Result<(Option<NaiveDate>, Option<NaiveDate>)> {
    let parse = |raw: &str| {
        let date = NaiveDate::parse_from_str(raw, "%Y-%m-%d")?;
        if date.format("%Y-%m-%d").to_string() != raw {
            bail!("日期应为 YYYY-MM-DD: {raw}");
        }
        Ok(date)
    };
    let since = since.map(parse).transpose()?;
    let until = until.map(parse).transpose()?;
    if matches!((since, until), (Some(a), Some(b)) if a > b) {
        bail!("since 晚于 until");
    }
    Ok((since, until))
}

fn in_range(
    entry: &SessionIndexEntry,
    (since, until): (Option<NaiveDate>, Option<NaiveDate>),
) -> bool {
    let date = entry.event_time().map(|t| t.date_naive());
    since.is_none_or(|min| date.is_some_and(|d| d >= min))
        && until.is_none_or(|max| date.is_some_and(|d| d <= max))
}

fn read_file(store: &ProjectStore, path: &str) -> Result<String> {
    Ok(fs::read_to_string(store.resolve_memory_file(path)?)?)
}

pub fn list_sessions(store: &ProjectStore, request: &ListRequest) -> Result<ListResult> {
    let range = date_range(request.since.as_deref(), request.until.as_deref())?;
    let mut entries = store.load_index_meta()?.sessions;
    entries.retain(|entry| in_range(entry, range));
    entries.sort_by_cached_key(|s| (s.event_time(), s.session_id.clone()));
    let sessions = entries
        .into_iter()
        .map(|s| {
            let raw = read_file(store, &s.raw_rel_path.replace('\\', "/"))?;
            let parsed = parse_session_markdown(&raw)?;
            let users: Vec<_> = parsed.blocks.iter().filter(|b| b.role == "user").collect();
            let user_preview = request.with_preview.then(|| {
                users
                    .iter()
                    .flat_map(|b| b.content.split_whitespace())
                    .enumerate()
                    .flat_map(|(i, word)| (i != 0).then_some(' ').into_iter().chain(word.chars()))
                    .take(360)
                    .collect()
            });
            Ok(SessionInfo {
                session_id: s.session_id,
                path: s.raw_rel_path,
                pruned_path: s.pruned_rel_path,
                date: s.date,
                event_at: s.event_at,
                title: s.title,
                host: s.host,
                total_blocks: parsed.blocks.len(),
                user_blocks: users.len(),
                assistant_blocks: parsed.blocks.len() - users.len(),
                raw_bytes: raw.len(),
                user_bytes: users.iter().map(|b| b.content.len()).sum(),
                dreamed_at: s.dreamed_at,
                facts_count: s.key_facts.len(),
                key_facts: Vec::new(),
                entities: s.entities,
                user_preview,
            })
        })
        .collect::<Result<_>>()?;
    Ok(ListResult { sessions })
}

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct FactsRequest {
    pub since: Option<String>,
    pub until: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FactTimelineEntry {
    pub session_id: String,
    pub session_date: String,
    pub event_date: Option<String>,
    pub title: String,
    pub text: String,
    pub source_ref: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FactsResult {
    pub total_facts: usize,
    pub total_sessions_with_facts: usize,
    pub rules: Vec<LongTermRule>,
    pub retired_rules: Vec<RetiredRule>,
    pub pending: Vec<PendingChange>,
    pub facts: Vec<FactTimelineEntry>,
}

pub fn list_facts(store: &ProjectStore, request: &FactsRequest) -> Result<FactsResult> {
    let range = date_range(request.since.as_deref(), request.until.as_deref())?;
    let meta = store.load_index_meta()?;
    let pending = store.load_pending()?;
    let mut facts = Vec::new();
    let mut sessions_with_facts = 0usize;
    for entry in &meta.sessions {
        if entry.key_facts.is_empty() {
            continue;
        }
        let mut added = false;
        for f in &entry.key_facts {
            let eff_date = f
                .event_date
                .as_deref()
                .and_then(|d| NaiveDate::parse_from_str(d, "%Y-%m-%d").ok())
                .or_else(|| entry.event_time().map(|t| t.date_naive()));
            let ok = range.0.is_none_or(|min| eff_date.is_some_and(|d| d >= min))
                && range.1.is_none_or(|max| eff_date.is_some_and(|d| d <= max));
            if !ok {
                continue;
            }
            facts.push(FactTimelineEntry {
                session_id: entry.session_id.clone(),
                session_date: entry.date.clone(),
                event_date: f.event_date.clone(),
                title: entry.title.clone(),
                text: f.text.clone(),
                source_ref: f.source_ref.clone(),
            });
            added = true;
        }
        if added {
            sessions_with_facts += 1;
        }
    }
    facts.sort_by(|a, b| {
        let ka = a.event_date.as_deref().unwrap_or(&a.session_date);
        let kb = b.event_date.as_deref().unwrap_or(&b.session_date);
        ka.cmp(kb)
            .then_with(|| a.session_date.cmp(&b.session_date))
            .then_with(|| a.source_ref.cmp(&b.source_ref))
    });
    Ok(FactsResult {
        total_facts: facts.len(),
        total_sessions_with_facts: sessions_with_facts,
        rules: meta.rules,
        retired_rules: meta.retired_rules,
        pending,
        facts,
    })
}

fn validate_options(role: &str, view: &str) -> Result<()> {
    if !matches!(role, "all" | "user" | "assistant") {
        bail!("无效的 role: {role}");
    }
    if !matches!(view, "auto" | "raw" | "pruned") {
        bail!("无效的 view: {view}");
    }
    Ok(())
}

fn session_path<'a>(s: &'a SessionIndexEntry, view: &str) -> Option<&'a str> {
    match view {
        "raw" => Some(&s.raw_rel_path),
        "pruned" => s.pruned_rel_path.as_deref(),
        _ => s.pruned_rel_path.as_deref().or(Some(&s.raw_rel_path)),
    }
}

fn view_used(path: &str) -> &str {
    if path.starts_with("pruned/") {
        "pruned"
    } else {
        "raw"
    }
}

fn speaker_tag(role: &str) -> &'static str {
    if role == "user" {
        "[USER]"
    } else {
        "[ASSISTANT]"
    }
}

fn resolve_target(
    store: &ProjectStore,
    target: &str,
    view: &str,
) -> Result<(String, Option<SessionIndexEntry>)> {
    if !is_safe_relative_path(target) {
        bail!("无效的读取目标: {target}");
    }
    if target == "INDEX.md" {
        return Ok((target.to_string(), None));
    }
    let explicit = target.ends_with(".md")
        && (target.starts_with("sessions/") || target.starts_with("pruned/"));
    if target.contains('/') && !explicit {
        bail!("无效的会话路径: {target}");
    }
    let entry = store.load_index_meta()?.sessions.into_iter().find(|s| {
        if explicit {
            s.raw_rel_path.replace('\\', "/") == target
                || s.pruned_rel_path
                    .as_deref()
                    .is_some_and(|path| path.replace('\\', "/") == target)
        } else {
            s.session_id == target
        }
    });
    let path = if explicit && (view == "auto" || view == view_used(target)) {
        target.to_string()
    } else if let Some(s) = &entry {
        session_path(s, view)
            .ok_or_else(|| anyhow!("会话没有精简版: {target}"))?
            .replace('\\', "/")
    } else {
        bail!("找不到会话或指定版本: {target}");
    };
    Ok((path, entry))
}

pub fn read_memory(store: &ProjectStore, request: &ReadRequest) -> Result<ReadResult> {
    validate_options(&request.role, &request.view)?;
    let (path, entry) = resolve_target(store, &request.target.replace('\\', "/"), &request.view)?;
    let raw = read_file(store, &path)?;
    let mut block_line = None;
    let (title, session_date, rendered) = if path == "INDEX.md" {
        (
            raw.lines()
                .next()
                .unwrap_or("")
                .trim_start_matches("# ")
                .to_string(),
            None,
            raw,
        )
    } else {
        let parsed = parse_session_markdown(&raw)?;
        let (_, spans) = transcript_layout(&raw);
        let mut rendered = String::new();
        if request.role != "all" {
            rendered.push_str(&format!(
                "# {}\n- session_id: {}\n- started_at: {}\n\n## 变更区\n",
                parsed.title, parsed.session_id, parsed.started_at
            ));
            for line in &parsed.change_lines {
                rendered.push_str(line);
                rendered.push('\n');
            }
            rendered.push_str("\n## 会话原话\n\n");
        }
        let mut cursor = 0;
        let mut line_number = rendered.lines().count() + 1;
        for (block, span) in parsed.blocks.iter().zip(&spans) {
            if request.role != "all" && request.role != block.role {
                continue;
            }
            if request.role == "all" {
                rendered.push_str(&raw[cursor..span.header]);
                line_number = span.line;
            }
            if request.around_block.as_deref() == Some(&block.block_id) {
                block_line = Some(line_number);
            }
            let speaker = speaker_tag(&block.role).trim_matches(['[', ']']);
            let original_header = &raw[span.header..span.body];
            let line_ending = if original_header.ends_with("\r\n") {
                "\r\n"
            } else if original_header.ends_with('\n') {
                "\n"
            } else {
                ""
            };
            rendered.push_str(&format!(
                "### {} [{} | {}]{}",
                block.block_id, speaker, block.timestamp, line_ending
            ));
            if request.role == "all" {
                cursor = span.body;
            } else {
                rendered.push_str(&raw[span.body..span.end]);
                line_number += 1 + raw[span.body..span.end].lines().count();
            }
        }
        if request.role == "all" {
            rendered.push_str(&raw[cursor..]);
        }
        let date = entry.as_ref().map(|s| s.date.clone()).or_else(|| {
            crate::storage::parse_flexible_timestamp(&parsed.started_at)
                .map(|t| t.date_naive().to_string())
        });
        let title = entry.map_or(parsed.title, |s| s.title);
        (title, date, rendered)
    };
    if request.around_block.is_some() && block_line.is_none() {
        bail!(
            "指定版本与角色中找不到块: {}",
            request.around_block.as_deref().unwrap_or("")
        );
    }

    let lines: Vec<_> = rendered.split_inclusive('\n').collect();
    let limit = request.limit.clamp(1, 1000);
    let max_chars = request.max_chars.clamp(1, 60_000);
    let start = block_line
        .or(request.around_line)
        .map_or(request.start, |line| line.saturating_sub(limit / 2))
        .clamp(1, lines.len() + 1);
    let mut content = String::new();
    let mut remaining = max_chars;
    let mut end = start - 1;
    let mut next_start = None;
    let mut next_start_char = None;
    let mut reason = None;
    for (index, line) in lines.iter().enumerate().skip(start - 1) {
        let number = index + 1;
        if number - start == limit {
            next_start = Some(number);
            reason = Some("line_limit".into());
            break;
        }
        let offset = if number == start {
            request.start_char
        } else {
            0
        };
        let mut chars = line.char_indices();
        let begin = chars.nth(offset).map_or(line.len(), |(byte, _)| byte);
        let slice = &line[begin..];
        if let Some((byte, _)) = slice.char_indices().nth(remaining) {
            if end < start {
                content.push_str(&slice[..byte]);
                end = number;
                next_start_char = Some(offset + remaining);
            }
            next_start = Some(number);
            reason = Some("char_limit".into());
            break;
        }
        remaining -= slice.chars().count();
        content.push_str(slice);
        end = number;
    }
    Ok(ReadResult {
        target: request.target.clone(),
        view_used: view_used(&path).into(),
        resolved_path: path,
        role_filter: request.role.clone(),
        session_date,
        title,
        start,
        end,
        total_lines: lines.len(),
        returned_chars: content.chars().count(),
        total_chars: rendered.chars().count(),
        truncated: reason.is_some(),
        truncated_reason: reason,
        next_start,
        next_start_char,
        content,
    })
}

pub fn read_memory_batch(
    store: &ProjectStore,
    requests: &[ReadRequest],
) -> Result<Vec<ReadResult>> {
    requests
        .iter()
        .map(|request| read_memory(store, request))
        .collect()
}

fn is_cjk(c: char) -> bool {
    matches!(c, '\u{3400}'..='\u{4dbf}' | '\u{4e00}'..='\u{9fff}' | '\u{f900}'..='\u{faff}'
        | '\u{20000}'..='\u{2fa1f}' | '\u{30000}'..='\u{323af}' | '\u{3040}'..='\u{30ff}'
        | '\u{1100}'..='\u{11ff}' | '\u{3130}'..='\u{318f}' | '\u{ac00}'..='\u{d7af}')
}

fn americanize(word: &str) -> String {
    match word {
        "centre" => return "center".into(),
        "theatre" => return "theater".into(),
        "metre" => return "meter".into(),
        "catalogue" => return "catalog".into(),
        "grey" => return "gray".into(),
        // -our changes in this spelling family, while words like hour and sour retain it.
        "colour" | "favour" | "favourite" | "flavour" | "neighbour" | "behaviour" | "honour"
        | "humour" | "labour" | "odour" | "harbour" | "rumour" | "vapour" | "vigour" | "ardour"
        | "armour" | "clamour" | "glamour" | "parlour" | "saviour" | "splendour" | "valour" => {
            return word.replacen("our", "or", 1);
        }
        _ => {}
    }
    for (suffix, replacement) in [("ised", "ized"), ("ising", "izing"), ("ise", "ize")] {
        if word.len() >= 5 {
            if let Some(base) = word.strip_suffix(suffix) {
                return format!("{base}{replacement}");
            }
        }
    }
    if word.ends_with("lled") || word.ends_with("lling") {
        // British inflection doubles final l after an unstressed vowel in these forms.
        for root in [
            "travel", "cancel", "label", "model", "level", "signal", "channel", "fuel", "dial",
            "panel", "revel", "quarrel",
        ] {
            if let Some(suffix) = word.strip_prefix(root) {
                if matches!(suffix, "led" | "ling") {
                    return format!("{root}{}", &suffix[1..]);
                }
            }
        }
    }
    word.into()
}

fn strip_silent_e(mut word: String) -> String {
    let bytes = word.as_bytes();
    if bytes.len() >= 4
        && bytes.ends_with(b"e")
        && !matches!(bytes[bytes.len() - 2], b'a' | b'e' | b'i' | b'o' | b'u' | b'y')
    {
        word.pop();
    }
    word
}

fn english_stem(word: &str) -> String {
    let word = americanize(word);
    if word.len() < 4 || !word.bytes().all(|b| b.is_ascii_alphabetic()) {
        return word;
    }
    if let Some(base) = word
        .strip_suffix("ies")
        .or_else(|| word.strip_suffix("ied"))
    {
        if base.len() > 1 {
            return americanize(&format!("{base}y"));
        }
    }
    for suffix in ["ing", "ed"] {
        if let Some(base) = word
            .strip_suffix(suffix)
            .filter(|s| s.len() >= 2 && s.bytes().any(|b| b"aeiouy".contains(&b)))
        {
            let bytes = base.as_bytes();
            let stem = if bytes.len() > 2
                && bytes[bytes.len() - 2] == bytes[bytes.len() - 1]
                && b"bdgmnprt".contains(bytes.last().unwrap())
            {
                &base[..base.len() - 1]
            } else {
                base
            };
            return strip_silent_e(americanize(stem));
        }
    }
    let stem = if word.ends_with("ly") {
        &word[..word.len() - 2]
    } else if ["sses", "shes", "ches", "xes", "zes", "oes"]
        .iter()
        .any(|end| word.ends_with(end))
    {
        &word[..word.len() - 2]
    } else if word.ends_with('s') && !["ss", "us", "is"].iter().any(|end| word.ends_with(end)) {
        &word[..word.len() - 1]
    } else {
        &word
    };
    strip_silent_e(americanize(stem))
}

fn tokenize(text: &str, emit_joined_hyphens: bool, mut emit: impl FnMut(String, usize)) {
    let mut word_start = None;
    let mut prev_hyphen_word: Option<(usize, String)> = None;
    let mut previous_cjk = None;
    for (index, c) in text
        .char_indices()
        .chain(std::iter::once((text.len(), '\0')))
    {
        if c.is_ascii_alphanumeric() {
            word_start.get_or_insert(index);
            previous_cjk = None;
            continue;
        }
        if let Some(start) = word_start.take() {
            let word = text[start..index].to_ascii_lowercase();
            let stem = if stop_word(&word) {
                word.clone()
            } else {
                english_stem(&word)
            };
            emit(stem, start);
            if emit_joined_hyphens {
                if let Some((prev_start, prev_word)) = prev_hyphen_word.take() {
                    let joined = format!("{prev_word}{word}");
                    if joined.len() <= 24 && joined.bytes().all(|b| b.is_ascii_alphanumeric()) {
                        emit(english_stem(&joined), prev_start);
                    }
                }
                if c == '-' {
                    prev_hyphen_word = Some((start, word));
                }
            }
        } else if c != '-' {
            prev_hyphen_word = None;
        }
        if is_cjk(c) {
            emit(c.to_string(), index);
            if let Some(start) = previous_cjk {
                emit(text[start..index + c.len_utf8()].to_string(), start);
            }
            previous_cjk = Some(index);
        } else {
            previous_cjk = None;
        }
    }
}

fn stop_word(word: &str) -> bool {
    matches!(
        word,
        "a" | "an"
            | "the"
            | "and"
            | "or"
            | "but"
            | "if"
            | "to"
            | "of"
            | "in"
            | "on"
            | "for"
            | "as"
            | "at"
            | "by"
            | "from"
            | "with"
            | "about"
            | "into"
            | "it"
            | "is"
            | "be"
            | "am"
            | "are"
            | "was"
            | "were"
            | "been"
            | "being"
            | "that"
            | "this"
            | "these"
            | "those"
            | "he"
            | "she"
            | "they"
            | "we"
            | "you"
            | "i"
            | "me"
            | "my"
            | "your"
            | "our"
            | "them"
            | "their"
            | "his"
            | "her"
            | "do"
            | "did"
            | "does"
            | "have"
            | "has"
            | "had"
            | "can"
            | "could"
            | "will"
            | "would"
            | "should"
            | "what"
            | "which"
            | "when"
            | "where"
            | "who"
            | "how"
    )
}

struct Query {
    terms: HashMap<String, usize>,
    phrase: String,
    require_all: bool,
}

impl Query {
    fn new(text: &str, require_all: bool) -> Result<Self> {
        let mut distinct = HashSet::new();
        tokenize(text, false, |term, _| {
            distinct.insert(term);
        });
        if distinct.is_empty() {
            bail!("查询必须包含可检索的文字或数字");
        }
        let mut distinct: Vec<_> = distinct.into_iter().collect();
        distinct.sort_unstable();
        if distinct.iter().any(|s| !stop_word(s)) {
            distinct.retain(|s| !stop_word(s));
        }
        let phrase = text
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .to_lowercase();
        Ok(Self {
            terms: distinct
                .into_iter()
                .enumerate()
                .map(|(i, term)| (term, i))
                .collect(),
            phrase,
            require_all,
        })
    }

    fn matches(&self, count: usize) -> bool {
        count > 0 && (!self.require_all || count == self.terms.len())
    }
}

#[derive(Default)]
struct Terms {
    counts: HashMap<usize, usize>,
    first: Option<usize>,
    hits: Vec<(usize, usize)>,
    length: usize,
    phrase: bool,
}

impl Terms {
    fn new(text: &str, query: &Query) -> Self {
        let mut terms = Self::default();
        tokenize(text, true, |term, pos| {
            if !stop_word(&term) || query.terms.contains_key(&term) {
                terms.length += 1;
            }
            if let Some(&id) = query.terms.get(&term) {
                *terms.counts.entry(id).or_default() += 1;
                terms.first = Some(terms.first.map_or(pos, |start| start.min(pos)));
                if terms.hits.len() < 128 {
                    terms.hits.push((id, pos));
                }
            }
        });
        if terms.first.is_some() {
            terms.phrase = text
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
                .to_lowercase()
                .contains(&query.phrase);
        }
        terms
    }
}

struct Document {
    entry: SessionIndexEntry,
    path: String,
    blocks: Vec<(MessageBlock, Terms, usize, usize)>,
    facts: Vec<(SessionFact, Terms)>,
    metadata: Terms,
    counts: HashMap<usize, (usize, f64)>,
    length: usize,
    phrase_bonus: f64,
}

fn score(
    counts: impl Iterator<Item = (usize, (usize, f64))>,
    length: usize,
    average: f64,
    idf: &[f64],
) -> f64 {
    let norm = 1.5 * (0.25 + 0.75 * length as f64 / average.max(1.0));
    let mut term_scores: Vec<_> = counts
        .map(|(id, (tf, weighted_tf))| (id, idf[id] * weighted_tf * 2.5 / (tf as f64 + norm)))
        .collect();
    term_scores.sort_unstable_by_key(|(id, _)| *id);
    term_scores.into_iter().map(|(_, score)| score).sum()
}

fn weight(role: &str, field_role: &str) -> f64 {
    if role == "all" && field_role == "user" {
        1.4
    } else {
        1.0
    }
}

fn best_hit_pos(hits: &[(usize, usize)], fallback: usize, idf: &[f64], limit: usize) -> usize {
    if hits.len() <= 1 {
        return fallback;
    }
    let half = (limit / 2).max(32);
    let mut best_pos = fallback;
    let mut best_score = -1.0_f64;
    let mut seen = HashSet::new();
    for &(_, center) in hits {
        let lo = center.saturating_sub(half);
        let hi = center.saturating_add(half);
        seen.clear();
        let mut sc = 0.0_f64;
        for &(tid, pos) in hits {
            if pos >= lo && pos <= hi {
                let w = idf.get(tid).copied().unwrap_or(1.0).max(0.05);
                if seen.insert(tid) {
                    sc += w;
                } else {
                    sc += w * 0.1;
                }
            }
        }
        if sc > best_score {
            best_score = sc;
            best_pos = center;
        }
    }
    best_pos
}

fn excerpt(content: &str, hit: usize, limit: usize) -> String {
    let hit_chars = content[..hit].chars().count();
    let total = content.chars().count();
    let start = hit_chars
        .saturating_sub(limit / 2)
        .min(total.saturating_sub(limit));
    content.chars().skip(start).take(limit).collect()
}

pub fn search_memory(store: &ProjectStore, request: &SearchRequest) -> Result<SearchResult> {
    validate_options(&request.role, &request.view)?;
    if !matches!(request.mode.as_str(), "all" | "any") {
        bail!("无效的检索 mode: {}", request.mode);
    }
    let query = Query::new(&request.query, request.mode == "all")?;
    let range = date_range(request.since.as_deref(), request.until.as_deref())?;
    let meta = store.load_index_meta()?;
    let eligible: HashSet<_> = meta
        .sessions
        .iter()
        .filter(|s| in_range(s, range))
        .map(|s| s.session_id.clone())
        .collect();
    let mut documents = Vec::new();
    let mut df = vec![0; query.terms.len()];
    let mut total_length = 0;
    let mut block_count = 0;
    let mut block_length = 0;

    for mut entry in meta
        .sessions
        .into_iter()
        .filter(|s| eligible.contains(&s.session_id))
    {
        let Some(path) = session_path(&entry, &request.view).map(|p| p.replace('\\', "/")) else {
            continue;
        };
        let raw = read_file(store, &path)?;
        let (_, spans) = transcript_layout(&raw);
        let blocks: Vec<_> = parse_session_markdown(&raw)?
            .blocks
            .into_iter()
            .zip(spans)
            .filter(|(b, _)| request.role == "all" || request.role == b.role)
            .map(|(block, span)| {
                let terms = Terms::new(&block.content, &query);
                let end_line = span.line + block.content.lines().count();
                block_count += 1;
                block_length += terms.length;
                (block, terms, span.line, end_line)
            })
            .collect();
        // Titles can be derived from user messages, as can the entities and indexed facts.
        let metadata_text = if request.role == "assistant" {
            String::new()
        } else {
            format!("{}\n{}", entry.title, entry.entities.join("\n"))
        };
        let metadata = Terms::new(&metadata_text, &query);
        let facts = if request.include_facts && request.role != "assistant" {
            std::mem::take(&mut entry.key_facts)
                .into_iter()
                .map(|fact| {
                    let terms = Terms::new(&fact.text, &query);
                    (fact, terms)
                })
                .collect::<Vec<_>>()
        } else {
            Vec::new()
        };
        let mut doc = Document {
            entry,
            path,
            blocks,
            facts,
            metadata,
            counts: HashMap::new(),
            length: 0,
            phrase_bonus: 0.0,
        };
        for (terms, weight) in std::iter::once((&doc.metadata, 1.0))
            .chain(
                doc.blocks
                    .iter()
                    .map(|(b, t, _, _)| (t, weight(&request.role, &b.role))),
            )
            .chain(
                doc.facts
                    .iter()
                    .map(|(_, t)| (t, weight(&request.role, "user"))),
            )
        {
            doc.length += terms.length;
            for (&id, &n) in &terms.counts {
                let (count, weighted) = doc.counts.entry(id).or_default();
                *count += n;
                *weighted += n as f64 * weight;
            }
            if terms.phrase {
                doc.phrase_bonus = doc.phrase_bonus.max(weight);
            }
        }
        total_length += doc.length;
        for &id in doc.counts.keys() {
            df[id] += 1;
        }
        documents.push(doc);
    }

    let scanned = documents.len();
    let idf: Vec<_> = df
        .into_iter()
        .map(|n| (1.0 + (scanned as f64 - n as f64 + 0.5) / (n as f64 + 0.5)).ln())
        .collect();
    let average = total_length as f64 / scanned.max(1) as f64;
    let average_block = block_length as f64 / block_count.max(1) as f64;
    let mut hits = Vec::new();
    for doc in documents
        .into_iter()
        .filter(|doc| query.matches(doc.counts.len()))
    {
        let doc_score = score(doc.counts.into_iter(), doc.length, average, &idf) + doc.phrase_bonus;
        let mut windows: Vec<_> = doc
            .blocks
            .into_iter()
            .filter_map(|(block, terms, start_line, end_line)| {
                let pos = terms.first?;
                let weight = weight(&request.role, &block.role);
                let score = score(
                    terms
                        .counts
                        .into_iter()
                        .map(|(id, n)| (id, (n, n as f64 * weight))),
                    terms.length,
                    average_block,
                    &idf,
                ) + f64::from(terms.phrase) * weight;
                let snippet_limit = request.snippet_chars.clamp(1, 60_000);
                let center = best_hit_pos(&terms.hits, pos, &idf, snippet_limit);
                Some(SearchWindow {
                    block_id: block.block_id,
                    speaker_tag: speaker_tag(&block.role).into(),
                    role: block.role,
                    timestamp: block.timestamp,
                    start_line,
                    end_line,
                    score,
                    excerpt: excerpt(&block.content, center, snippet_limit),
                })
            })
            .collect();
        windows.sort_by(|a, b| {
            b.score
                .total_cmp(&a.score)
                .then(a.start_line.cmp(&b.start_line))
        });
        windows.truncate(request.max_windows.min(8));
        hits.push(SearchHit {
            session_id: doc.entry.session_id,
            title: doc.entry.title,
            date: doc.entry.date,
            event_at: doc.entry.event_at,
            view_used: view_used(&doc.path).into(),
            path: doc.path,
            score: doc_score,
            windows,
            matched_facts: doc
                .facts
                .into_iter()
                .filter(|(_, terms)| terms.first.is_some())
                .map(|(f, _)| f)
                .collect(),
        });
    }
    hits.sort_by(|a, b| {
        b.score
            .total_cmp(&a.score)
            .then(a.session_id.cmp(&b.session_id))
    });
    let total_matching_sessions = hits.len();
    hits.truncate(request.limit.min(50));
    let mut matched_facts = Vec::new();
    for fact in hits.iter().flat_map(|hit| &hit.matched_facts) {
        if !matched_facts.contains(fact) {
            matched_facts.push(fact.clone());
            if matched_facts.len() >= 40 {
                break;
            }
        }
    }

    let mut matched_rules = Vec::new();
    let mut matched_pending = Vec::new();
    if request.role != "assistant" {
        for rule in meta.rules {
            if query.matches(Terms::new(&rule.text, &query).counts.len()) {
                matched_rules.push(rule);
            }
        }
        for pending in store
            .load_pending()?
            .into_iter()
            .filter(|p| eligible.contains(&p.session_id))
        {
            let mut text = format!(
                "{} {} {}",
                pending.kind.label(),
                pending.target_rule.as_deref().unwrap_or(""),
                pending.note.as_deref().unwrap_or("")
            );
            let (path, id) = match store.validate_source_ref(
                &format!("{}#{}", pending.session_rel_path, pending.block_id),
                true,
            ) {
                Ok(source) => source,
                Err(_) => continue,
            };
            let raw = read_file(store, &path)?;
            if let Some(block) = parse_session_markdown(&raw)?
                .blocks
                .into_iter()
                .find(|b| b.block_id == id)
            {
                text.push('\n');
                text.push_str(&block.content);
            }
            if query.matches(Terms::new(&text, &query).counts.len()) {
                matched_pending.push(pending);
            }
        }
    }
    Ok(SearchResult {
        truncated_hits: hits.len() < total_matching_sessions,
        hits,
        matched_facts,
        matched_rules,
        matched_pending,
        total_sessions_scanned: scanned,
        total_matching_sessions,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spelling_inflections_numbers_and_cjk_boundaries() {
        for (left, right) in [
            ("favourite", "favorite"),
            ("colours", "color"),
            ("neighbours", "neighbor"),
            ("flavour", "flavor"),
            ("organise", "organized"),
            ("organising", "organize"),
            ("centres", "center"),
            ("theatre", "theater"),
            ("metre", "meter"),
            ("catalogue", "catalog"),
            ("grey", "gray"),
            ("travelled", "travelling"),
            ("cancelled", "cancelling"),
            ("running", "run"),
            ("jogging", "jog"),
            ("shopping", "shop"),
            ("swimming", "swim"),
            ("planning", "planned"),
            ("getting", "get"),
            ("stopped", "stop"),
            ("dropped", "drop"),
            ("studies", "studied"),
            ("boxes", "box"),
            ("quickly", "quick"),
            ("baking", "bake"),
            ("baked", "bake"),
            ("rearranging", "rearrange"),
            ("purchased", "purchase"),
            ("purchasing", "purchase"),
            ("replaced", "replace"),
            ("upgraded", "upgrade"),
            ("updated", "update"),
            ("serviced", "service"),
            ("biking", "bikes"),
            ("living", "live"),
            ("moving", "move"),
        ] {
            assert_eq!(english_stem(left), english_stem(right), "{left} vs {right}");
        }
        for word in ["hour", "virus", "class", "axis", "32", "500", "2019"] {
            assert_eq!(english_stem(word), word);
        }
        let mut tokens = Vec::new();
        tokenize("图书 馆32用户", true, |term, position| {
            tokens.push((term, position))
        });
        assert_eq!(
            tokens
                .iter()
                .map(|(term, _)| term.as_str())
                .collect::<Vec<_>>(),
            ["图", "书", "图书", "馆", "32", "用", "户", "用户"]
        );
        assert_eq!(tokens[4].1, "图书 馆".len());
        let query = Query::new("图书馆", true).unwrap();
        assert!(!query.matches(Terms::new("图 快书 近馆", &query).counts.len()));
        // Hyphenated compounds in documents also match unhyphenated queries.
        let q_rewatch = Query::new("rewatched", true).unwrap();
        assert!(q_rewatch.matches(Terms::new("I re-watched the movie", &q_rewatch).counts.len()));
        let q_email = Query::new("email", true).unwrap();
        assert!(q_email.matches(Terms::new("sent via e-mail", &q_email).counts.len()));
        let q_hyphen = Query::new("re-watched", true).unwrap();
        assert!(q_hyphen.matches(Terms::new("I re-watched the movie", &q_hyphen).counts.len()));
    }

    #[test]
    fn best_hit_pos_prefers_dense_rare_term_cluster() {
        let idf = vec![0.1, 2.5, 2.8];
        let hits = vec![(0, 10), (1, 1500), (2, 1520)];
        let picked = best_hit_pos(&hits, 10, &idf, 200);
        assert!(picked >= 1500, "expected rare cluster, got {picked}");
    }
}
