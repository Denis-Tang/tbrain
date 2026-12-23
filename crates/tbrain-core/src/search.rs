use crate::storage::{
    is_safe_relative_path, parse_session_markdown, IndexMeta, parse_source_ref_blocks, transcript_layout, LongTermRule, MessageBlock,
    ProjectStore, RetiredRule, SessionFact, SessionIndexEntry, TopicsRegistry,
};
use crate::origin::NOTICE;
use crate::temporal::{self, Mention, Span, Zone};
use crate::vector::{self, EmbedderRef, VectorCache};
use anyhow::{anyhow, bail, Result};
use chrono::NaiveDate;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;

pub const SEARCH_JSON_BUDGET: usize = 14_400;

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
    pub group_by: String,
    pub page: usize,
    /// "auto": time words in the query ("two weeks ago", "上周") rank sessions from that time
    /// first; "off": plain keyword search.
    pub time: String,
    /// Fixed "now" and zone for tests; otherwise `TBRAIN_NOW` / `TBRAIN_TZ` or the system clock.
    #[serde(skip)]
    pub clock: Option<(chrono::DateTime<chrono::Utc>, Zone)>,
    /// "auto": a local embedding model joins in when keywords have little to go on
    /// (docs/VECTOR.md); "off": keywords only.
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
            view: "auto".into(),
            since: None,
            until: None,
            limit: 12,
            max_windows: 3,
            snippet_chars: 1200,
            include_facts: true,
            group_by: "relevance".into(),
            page: 1,
            time: "auto".into(),
            clock: None,
            vector: "auto".into(),
            embedder: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChronologyEntry {
    pub hit: usize,
    pub window: usize,
    pub session_id: String,
    pub block_id: String,
    pub date: String,
    pub time_source: String,
    /// Whole days from this message to now, in local dates.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub days_ago: Option<i64>,
}

/// A time expression in a window, resolved against the date that message was written.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DateNote {
    pub text: String,
    pub date: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub approx: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub days_ago: Option<i64>,
}

/// How the query's time words were read. Sessions inside the window rank first; none are dropped.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TimeWindow {
    pub today: String,
    pub mentions: Vec<DateNote>,
    pub searched: Vec<String>,
    /// Sessions in the window that also match the keywords; they rank first.
    pub sessions_in_window: usize,
    /// Sessions in the window that match no keyword, listed after them.
    pub listed_by_time_only: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UnexpandedSession {
    pub session_id: String,
    pub date: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub matched_terms: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SearchResult {
    pub hits: Vec<SearchHit>,
    pub matched_facts: Vec<SessionFact>,
    pub matched_rules: Vec<LongTermRule>,
    pub total_sessions_scanned: usize,
    pub total_matching_sessions: usize,
    pub truncated_hits: bool,
    #[serde(default)]
    pub truncated_windows: bool,
    #[serde(default = "default_match_mode")]
    pub match_mode: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub partial_hits: Vec<SearchHit>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub chronology: Vec<ChronologyEntry>,
    #[serde(default)]
    pub page: usize,
    #[serde(default)]
    pub has_more: bool,
    #[serde(default)]
    pub coverage_summary: String,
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
    /// "cross_language": every Chinese word of the query is absent from this memory;
    /// "few_hits": keywords matched fewer than three sessions.
    pub reason: String,
    pub used: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Sessions found by meaning alone (marked `by_meaning` on the hit).
    pub added_sessions: usize,
    /// Messages left without a vector this time (first run on a large project); see `tbrain vector warm`.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub uncomputed: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

fn default_match_mode() -> String {
    "exact".into()
}

/// Whether a hit shows words behind the current rule or a superseded version.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FlagStatus {
    #[default]
    Current,
    Superseded,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub flag_status: Option<FlagStatus>,
    /// No keyword matched; the vector fallback found this session by meaning.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub by_meaning: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SearchWindow {
    pub block_id: String,
    pub role: String,
    pub speaker_tag: String,
    pub timestamp: String,
    pub start_line: usize,
    pub end_line: usize,
    #[serde(default)]
    pub anchor_line: usize,
    pub score: f64,
    pub excerpt: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dates: Vec<DateNote>,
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

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ReadBatchItem {
    Success(ReadResult),
    Error { target: String, error: String },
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
                assistant_blocks: parsed.blocks.iter().filter(|b| b.role == "assistant").count(),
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
    pub facts: Vec<FactTimelineEntry>,
}

pub fn list_facts(store: &ProjectStore, request: &FactsRequest) -> Result<FactsResult> {
    let range = date_range(request.since.as_deref(), request.until.as_deref())?;
    let meta = store.load_index_meta()?;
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
    match role {
        "user" => "[USER]",
        "assistant" => "[ASSISTANT]",
        _ => "[HOST NOTICE]",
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
    let sessions = store.load_index_meta()?.sessions;
    let mut entry = sessions.iter().find(|s| {
        if explicit {
            s.raw_rel_path.replace('\\', "/") == target
                || s.pruned_rel_path
                    .as_deref()
                    .is_some_and(|path| path.replace('\\', "/") == target)
        } else {
            s.session_id == target
        }
    });
    // Readers often drop or mistype the `YYYY-MM/` directory (`sessions/<id>.md`, `<id>.md`).
    // When the literal target resolves to nothing, fall back to a unique file-stem match.
    let stem_fallback = entry.is_none()
        && target.ends_with(".md")
        && !(explicit && store.root.join(target).is_file());
    if stem_fallback {
        entry = unique_session_by_stem(&sessions, target)?;
    }
    let view = if stem_fallback && view == "auto" {
        view_used(target)
    } else {
        view
    };
    let path = if explicit && !stem_fallback && (view == "auto" || view == view_used(target)) {
        target.to_string()
    } else if let Some(s) = entry {
        session_path(s, view)
            .ok_or_else(|| anyhow!("会话没有精简版: {target}"))?
            .replace('\\', "/")
    } else {
        bail!("找不到会话或指定版本: {target}");
    };
    Ok((path, entry.cloned()))
}

fn unique_session_by_stem<'a>(
    sessions: &'a [SessionIndexEntry],
    target: &str,
) -> Result<Option<&'a SessionIndexEntry>> {
    fn file_stem(path: &str) -> Option<&str> {
        path.rsplit(['/', '\\']).next()?.strip_suffix(".md")
    }
    let Some(stem) = file_stem(target) else {
        return Ok(None);
    };
    let matches: Vec<_> = sessions
        .iter()
        .filter(|s| {
            s.session_id == stem
                || file_stem(&s.raw_rel_path) == Some(stem)
                || s.pruned_rel_path.as_deref().and_then(file_stem) == Some(stem)
        })
        .collect();
    if matches.len() > 1 {
        let candidates: Vec<_> = matches
            .iter()
            .map(|s| s.raw_rel_path.replace('\\', "/"))
            .collect();
        bail!(
            "会话路径不唯一: {target}；候选: {}（请改用完整路径）",
            candidates.join("、")
        );
    }
    Ok(matches.into_iter().next())
}

pub fn read_memory(store: &ProjectStore, request: &ReadRequest) -> Result<ReadResult> {
    validate_options(&request.role, &request.view)?;
    let (path, entry) = resolve_target(store, &request.target.replace('\\', "/"), &request.view)?;
    let raw = read_file(store, &path)?;
    let mut block_line = None;
    let mut header_lines = Vec::new();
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
            header_lines.push(line_number);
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
    let anchor = block_line.or(request.around_line);

    let (start, end, content, next_start, next_start_char, reason) = if let Some(anchor_line) =
        anchor.filter(|_| request.start_char == 0 && !lines.is_empty())
    {
        // Anchor-first allocation: guarantee the requested block/line fits before expanding context.
        let a = anchor_line.clamp(1, lines.len());
        let a_idx = a - 1;
        let line_chars: Vec<usize> = lines.iter().map(|l| l.chars().count()).collect();
        let mut lo = a_idx;
        let mut hi = a_idx;
        let mut used_chars = line_chars[a_idx];
        let mut anchor_truncated = false;

        if used_chars > max_chars {
            anchor_truncated = true;
        } else {
            // Only parsed headers end the anchored block. The body may quote any heading.
            let block_end = header_lines
                .into_iter()
                .find(|&line| line > a)
                .map_or(lines.len(), |line| line - 1);
            let mut probe = a_idx + 1;
            while probe < block_end
                && (hi - lo + 1) < limit
                && used_chars + line_chars[probe] <= max_chars
            {
                used_chars += line_chars[probe];
                hi = probe;
                probe += 1;
            }
            // Then expand symmetrically around the anchor while keeping chronological order.
            loop {
                let mut grew = false;
                if hi + 1 < lines.len()
                    && (hi - lo + 1) < limit
                    && used_chars + line_chars[hi + 1] <= max_chars
                {
                    hi += 1;
                    used_chars += line_chars[hi];
                    grew = true;
                }
                if lo > 0
                    && (hi - lo + 1) < limit
                    && used_chars + line_chars[lo - 1] <= max_chars
                {
                    lo -= 1;
                    used_chars += line_chars[lo];
                    grew = true;
                }
                if !grew {
                    break;
                }
            }
        }

        if anchor_truncated {
            let line = lines[a_idx];
            let byte = line
                .char_indices()
                .nth(max_chars)
                .map_or(line.len(), |(b, _)| b);
            (
                a,
                a,
                line[..byte].to_string(),
                Some(a),
                Some(max_chars),
                Some("char_limit".into()),
            )
        } else {
            let out: String = lines[lo..=hi].iter().copied().collect();
            let has_more_after = hi + 1 < lines.len();
            let has_more_before = lo > 0;
            let hit_line_limit = (hi - lo + 1) >= limit;
            let (ns, rsn) = if has_more_after {
                (
                    Some(hi + 2),
                    Some(if hit_line_limit { "line_limit" } else { "char_limit" }.into()),
                )
            } else if has_more_before {
                (
                    None,
                    Some(if hit_line_limit { "line_limit" } else { "char_limit" }.into()),
                )
            } else {
                (None, None)
            };
            (lo + 1, hi + 1, out, ns, None, rsn)
        }
    } else {
        let start = request.start.clamp(1, lines.len() + 1);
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
        (start, end, content, next_start, next_start_char, reason)
    };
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
) -> Vec<ReadBatchItem> {
    requests
        .iter()
        .map(|request| match read_memory(store, request) {
            Ok(result) => ReadBatchItem::Success(result),
            Err(error) => ReadBatchItem::Error {
                target: request.target.clone(),
                error: format!("{error:#}"),
            },
        })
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
        Ok(Self::from_terms(distinct, phrase, require_all))
    }

    fn from_terms(terms: Vec<String>, phrase: String, require_all: bool) -> Self {
        Self {
            terms: terms.into_iter().enumerate().map(|(i, term)| (term, i)).collect(),
            phrase,
            require_all,
        }
    }

    fn matches(&self, count: usize) -> bool {
        count > 0 && (!self.require_all || count == self.terms.len())
    }
}

#[derive(Clone, Copy)]
struct MatchPos {
    term_id: usize,
    byte_pos: usize,
    char_pos: usize,
}

#[derive(Default)]
struct Terms {
    counts: HashMap<usize, usize>,
    hits: Vec<MatchPos>,
    length: usize,
    phrase: bool,
}

impl Terms {
    fn new(text: &str, query: &Query) -> Self {
        let mut terms = Self::default();
        let mut raw_hits: Vec<(usize, usize)> = Vec::new();
        tokenize(text, true, |term, pos| {
            if !stop_word(&term) || query.terms.contains_key(&term) {
                terms.length += 1;
            }
            if let Some(&id) = query.terms.get(&term) {
                *terms.counts.entry(id).or_default() += 1;
                raw_hits.push((id, pos));
            }
        });
        if !raw_hits.is_empty() {
            // Keep up to 2048 hits; if a giant block exceeds that, downsample uniformly while
            // keeping both early and late occurrences so late updates are never dropped.
            if raw_hits.len() > 2048 {
                let step = raw_hits.len() as f64 / 2048.0;
                let mut sampled = Vec::with_capacity(2048);
                for i in 0..2048 {
                    let idx = ((i as f64) * step).floor() as usize;
                    sampled.push(raw_hits[idx.min(raw_hits.len() - 1)]);
                }
                if let Some(&last) = raw_hits.last() {
                    if sampled.last().copied() != Some(last) {
                        *sampled.last_mut().unwrap() = last;
                    }
                }
                raw_hits = sampled;
            }
            // Convert byte offsets to Unicode char offsets in a single forward pass.
            raw_hits.sort_by_key(|&(_, byte_pos)| byte_pos);
            let mut char_iter = text.char_indices().enumerate().peekable();
            let mut cur_char = 0usize;
            terms.hits = Vec::with_capacity(raw_hits.len());
            for (term_id, byte_pos) in raw_hits {
                while let Some(&(c_idx, (b_idx, _))) = char_iter.peek() {
                    if b_idx <= byte_pos {
                        cur_char = c_idx;
                        char_iter.next();
                    } else {
                        break;
                    }
                }
                terms.hits.push(MatchPos {
                    term_id,
                    byte_pos,
                    char_pos: cur_char,
                });
            }
            terms.phrase = !query.phrase.is_empty()
                && text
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
    metadata: Terms,
    entity_terms: HashSet<usize>,
    counts: HashMap<usize, (usize, f64)>,
    length: usize,
    phrase_bonus: f64,
    in_window: bool,
}

fn is_zero(n: &usize) -> bool {
    *n == 0
}

/// New message vectors one search may compute (about six seconds); older sessions wait for
/// `tbrain vector warm` or later searches.
const MAX_NEW_VECTORS: usize = 1000;
/// Sessions found by meaning alone that one search may add.
const MAX_ADDED_BY_MEANING: usize = 8;

/// Share of the best keyword score that a session inside the query's time window gains. Fixed
/// before measuring; on LongMemEval it beat ranking the window first (bench/README.md).
const TIME_PRIOR: f64 = 0.5;

/// More time words than this in one query are ignored (and not reported).
const MAX_TIME_WORDS: usize = 6;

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
        crate::storage::parse_flexible_timestamp(timestamp).map(|t| temporal::local_date(t, self.tz))
    }

    fn days_ago(&self, date: NaiveDate) -> i64 {
        (self.today - date).num_days()
    }

    /// Said inside a window, or (user messages) tells of an event inside one. Events coarser than
    /// a month ("this year") would match almost any window and are ignored.
    fn block_in_window(&self, block: &MessageBlock) -> bool {
        let Some(said) = self.date_of(&block.timestamp) else {
            return false;
        };
        if self.windows.iter().any(|w| w.contains(said)) {
            return true;
        }
        block.role == "user"
            && temporal::mentions(&block.content, said).iter().any(|m| {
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
}

/// Embeds every message of a project ahead of time so the first fallback does not wait.
/// Returns (messages, newly embedded).
pub fn warm_vectors(store: &ProjectStore, embedder: &EmbedderRef) -> Result<(usize, usize)> {
    let meta = store.load_index_meta()?;
    let mut contents = Vec::new();
    for entry in &meta.sessions {
        let Some(path) = session_path(entry, "auto").map(|p| p.replace('\\', "/")) else { continue };
        let raw = read_file(store, &path)?;
        contents.extend(parse_session_markdown(&raw)?.blocks.into_iter().filter(|b| b.role != NOTICE).map(|b| b.content));
    }
    let mut cache = VectorCache::load(VectorCache::path_for(&store.project_id, embedder.0.model()));
    let before = cache.len();
    let texts: Vec<&str> = contents.iter().map(String::as_str).collect();
    cache.vectors(embedder.0.as_ref(), &texts, None, usize::MAX)?;
    let added = cache.len() - before;
    cache.save()?;
    Ok((contents.len(), added))
}

/// docs/VECTOR.md: rank every eligible session by its most similar message, fuse with the keyword
/// order (reciprocal-rank fusion), and add the best sessions no keyword reached. Any failure
/// leaves the keyword result untouched, hands the in-window documents back for time listing and
/// is reported in the note.
#[allow(clippy::too_many_arguments)]
fn vector_fallback(
    store: &ProjectStore,
    request: &SearchRequest,
    reason: &str,
    ranked: &mut Vec<ScoredDoc>,
    window_docs: Vec<Document>,
    unmatched: Vec<Document>,
    limit: usize,
    snippet_limit: usize,
) -> (VectorNote, Vec<Document>) {
    let mut note = VectorNote {
        reason: reason.into(),
        used: false,
        model: None,
        added_sessions: 0,
        uncomputed: 0,
        note: None,
    };
    let embedder = match request.embedder.clone().map_or_else(vector::system_embedder, Ok) {
        Ok(e) => e,
        Err(why) => {
            note.note = Some(why);
            return (note, window_docs);
        }
    };
    note.model = Some(embedder.0.model().to_string());
    // Sessions no keyword reached, newest first, so a capped first run covers recent work.
    let mut pool: Vec<Document> = window_docs.into_iter().chain(unmatched).collect();
    pool.sort_by(|a, b| b.entry.event_time().cmp(&a.entry.event_time()));
    let mut texts: Vec<&str> = Vec::new();
    let mut owner: Vec<usize> = Vec::new();
    let mut sessions: Vec<&str> = Vec::new();
    for doc in ranked.iter() {
        for (_, _, content) in &doc.blocks_brief {
            texts.push(content);
            owner.push(sessions.len());
        }
        sessions.push(&doc.session_id);
    }
    for doc in &pool {
        for (block, ..) in &doc.blocks {
            texts.push(&block.content);
            owner.push(sessions.len());
        }
        sessions.push(&doc.entry.session_id);
    }
    let mut cache = VectorCache::load(VectorCache::path_for(&store.project_id, embedder.0.model()));
    let lookup = match cache.vectors(embedder.0.as_ref(), &texts, Some(&request.query), MAX_NEW_VECTORS) {
        Ok(lookup) => lookup,
        Err(err) => {
            note.note = Some(format!("向量计算失败，仅用关键词：{err:#}"));
            return (note, pool.into_iter().filter(|d| d.in_window).collect());
        }
    };
    if let Err(err) = cache.save() {
        note.note = Some(format!("向量缓存未能保存：{err:#}"));
    }
    if lookup.skipped > 0 {
        note.uncomputed = lookup.skipped;
        note.note = Some(format!("本次只为最近的消息计算了向量，另有 {} 条未计算；可运行 `tbrain vector warm`", lookup.skipped));
    }
    let query_vec = lookup.query.expect("query embedded");
    let mut best = vec![(f32::NEG_INFINITY, usize::MAX); sessions.len()];
    let mut block_of_session = vec![0usize; sessions.len()];
    for (i, v) in lookup.vectors.iter().enumerate() {
        let s = owner[i];
        if let Some(v) = v {
            let sim = vector::dot(&query_vec, v);
            if sim.is_finite() && sim > best[s].0 {
                best[s] = (sim, block_of_session[s]);
            }
        }
        block_of_session[s] += 1;
    }
    let mut by_meaning: Vec<usize> = (0..sessions.len()).filter(|&s| best[s].1 != usize::MAX).collect();
    by_meaning.sort_by(|&a, &b| best[b].0.total_cmp(&best[a].0).then(sessions[a].cmp(sessions[b])));
    let vector_order: Vec<String> = by_meaning.iter().map(|&s| sessions[s].to_string()).collect();
    let keyword_order: Vec<String> = ranked.iter().map(|d| d.session_id.clone()).collect();
    let keyword_count = ranked.len();

    let adds: Vec<(usize, usize)> = by_meaning
        .iter()
        .filter(|&&s| s >= keyword_count)
        .take(limit.min(MAX_ADDED_BY_MEANING))
        .map(|&s| (s - keyword_count, best[s].1))
        .collect();
    let mut pool: Vec<Option<Document>> = pool.into_iter().map(Some).collect();
    for (p, block_idx) in adds {
        if let Some(doc) = pool[p].take() {
            ranked.push(doc_from_block(doc, block_idx, snippet_limit, 0.0, true));
            note.added_sessions += 1;
        }
    }
    let fused = vector::rrf(&[keyword_order, vector_order]);
    let position: HashMap<&str, usize> = fused.iter().enumerate().map(|(i, s)| (s.as_str(), i)).collect();
    ranked.sort_by_key(|d| position.get(d.session_id.as_str()).copied().unwrap_or(usize::MAX));
    note.used = true;
    (note, Vec::new())
}

/// A hit for a session no keyword matched, opening on one of its messages.
fn doc_from_block(doc: Document, block_idx: usize, snippet_limit: usize, score: f64, by_meaning: bool) -> ScoredDoc {
    let event_sort_ts = doc.entry.event_time();
    let view = view_used(&doc.path).to_string();
    let in_window = doc.in_window;
    let (block, _, start_line, end_line) = &doc.blocks[block_idx];
    let window = SearchWindow {
        block_id: block.block_id.clone(),
        role: block.role.clone(),
        speaker_tag: speaker_tag(&block.role).into(),
        timestamp: block.timestamp.clone(),
        start_line: *start_line,
        end_line: *end_line,
        anchor_line: start_line + 1,
        score: 0.0,
        excerpt: excerpt_at_char(&block.content, 0, snippet_limit),
        dates: Vec::new(),
    };
    ScoredDoc {
        session_id: doc.entry.session_id,
        title: doc.entry.title,
        date: doc.entry.date,
        event_at: doc.entry.event_at,
        event_sort_ts,
        view_used: view,
        path: doc.path,
        hybrid_score: score,
        lexical_only_score: 0.0,
        has_direct_lexical_hit: false,
        matched_term_ids: HashSet::new(),
        has_rare_user_hit: false,
        in_window,
        by_meaning,
        matched_facts: Vec::new(),
        linked_facts: Vec::new(),
        ratified_predecessors: HashMap::new(),
        blocks_brief: doc.blocks.into_iter().map(|(b, _, _, _)| (b.block_id, b.role, b.content)).collect(),
        candidates: vec![CandidateWindow { window, term_ids: Vec::new(), block_idx }],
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

fn inverse_document_frequency(total: usize, matching: usize) -> f64 {
    (1.0 + (total as f64 - matching as f64 + 0.5) / (matching as f64 + 0.5)).ln()
}

fn term_ids(text: &str, query: &Query) -> HashSet<usize> {
    let mut ids = HashSet::new();
    tokenize(text, true, |term, _| {
        if let Some(&id) = query.terms.get(&term) {
            ids.insert(id);
        }
    });
    ids
}

struct TopicAlias {
    terms: HashSet<String>,
    original_ids: HashSet<usize>,
}

fn topic_aliases(registry: &TopicsRegistry, query: &Query) -> Vec<TopicAlias> {
    let mut siblings = BTreeMap::<String, HashSet<usize>>::new();
    for label in registry
        .canonical
        .iter()
        .flat_map(|(key, aliases)| std::iter::once(key).chain(aliases))
    {
        // Use the same stemming as the lexical query, including for plural aliases.
        let Ok(label_query) = Query::new(label, true) else {
            continue;
        };
        let original_ids: HashSet<_> = label_query
            .terms
            .keys()
            .filter_map(|term| query.terms.get(term).copied())
            .collect();
        if original_ids.len() == label_query.terms.len() {
            for sibling in registry.expand_term(label, 4) {
                siblings.entry(sibling).or_default().extend(&original_ids);
            }
        }
    }
    siblings
        .into_iter()
        .filter_map(|(label, original_ids)| {
            let terms = Query::new(&label, true).ok()?.terms.into_keys().collect();
            Some(TopicAlias {
                terms,
                original_ids,
            })
        })
        .collect()
}

fn fact_query_terms(fact: &SessionFact, query: &Query, aliases: &[TopicAlias]) -> HashSet<usize> {
    let mut ids = HashSet::new();
    for field in std::iter::once(&fact.text)
        .chain(&fact.topics)
        .chain(&fact.event_date)
    {
        let mut tokens = HashSet::new();
        tokenize(field, true, |term, _| {
            if let Some(&id) = query.terms.get(&term) {
                ids.insert(id);
            }
            if !aliases.is_empty() {
                tokens.insert(term);
            }
        });
        for alias in aliases {
            if alias.terms.is_subset(&tokens) {
                ids.extend(&alias.original_ids);
            }
        }
    }
    ids
}

fn block_score(terms: &Terms, average: f64, idf: &[f64], role_weight: f64) -> f64 {
    score(
        terms
            .counts
            .iter()
            .map(|(&id, &n)| (id, (n, n as f64 * role_weight))),
        terms.length,
        average,
        idf,
    )
}

fn window_score(
    bm25: f64,
    coverage: usize,
    query_len: usize,
    phrase: bool,
    role_weight: f64,
) -> f64 {
    bm25 + coverage as f64 / query_len.max(1) as f64 * 2.0 * role_weight
        + f64::from(phrase) * role_weight
}

fn weight(role: &str, field_role: &str) -> f64 {
    if role == "all" && field_role == "user" {
        1.4
    } else {
        1.0
    }
}

#[cfg(test)]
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

/// Pick up to 2 non-overlapping character-scale windows within a block:
/// primary window maximizes rare-term cluster density; optional secondary window
/// captures uncovered query terms or a distant late cluster in long blocks.
fn pick_block_centers(
    hits: &[MatchPos],
    total_chars: usize,
    idf: &[f64],
    limit: usize,
) -> Vec<(MatchPos, Vec<usize>)> {
    if hits.is_empty() {
        return Vec::new();
    }
    let eval_window = |center_char: usize, bonus_covered: &HashSet<usize>| -> (f64, Vec<usize>) {
        let lo = window_start(center_char, total_chars, limit);
        let hi = lo.saturating_add(limit);
        let mut seen = HashSet::new();
        let mut sc = 0.0_f64;
        for h in hits {
            if h.char_pos >= lo && h.char_pos < hi {
                let w = idf.get(h.term_id).copied().unwrap_or(1.0).max(0.05);
                if seen.insert(h.term_id) {
                    sc += if bonus_covered.contains(&h.term_id) {
                        w * 0.45
                    } else {
                        w
                    };
                } else {
                    sc += w * 0.08;
                }
            }
        }
        let mut tids: Vec<usize> = seen.into_iter().collect();
        tids.sort_unstable();
        (sc, tids)
    };

    let empty = HashSet::new();
    let mut best_first = hits[0];
    let mut best_first_score = -1.0_f64;
    let mut best_first_terms = Vec::new();
    for &h in hits {
        let (sc, tids) = eval_window(h.char_pos, &empty);
        if sc > best_first_score {
            best_first_score = sc;
            best_first = h;
            best_first_terms = tids;
        }
    }

    let mut out = vec![(best_first, best_first_terms.clone())];
    // Consider a second non-overlapping window only if the block has distant hits.
    let first_covered: HashSet<usize> = best_first_terms.into_iter().collect();
    let mut best_second: Option<(MatchPos, f64, Vec<usize>)> = None;
    for &h in hits {
        if h.char_pos.abs_diff(best_first.char_pos) < limit {
            continue;
        }
        let (sc, tids) = eval_window(h.char_pos, &first_covered);
        let has_new = tids.iter().any(|t| !first_covered.contains(t));
        let eff = if has_new { sc * 1.35 } else { sc };
        if best_second.as_ref().is_none_or(|(_, bsc, _)| eff > *bsc) {
            best_second = Some((h, eff, tids));
        }
    }
    if let Some((h2, _, tids2)) = best_second {
        out.push((h2, tids2));
    }
    out
}

fn window_start(center: usize, total: usize, limit: usize) -> usize {
    center.saturating_sub(limit / 2).min(total.saturating_sub(limit))
}

fn excerpt_at_char(content: &str, hit_char: usize, limit: usize) -> String {
    let total = content.chars().count();
    if total <= limit {
        return content.to_string();
    }
    let start = window_start(hit_char, total, limit);
    content.chars().skip(start).take(limit).collect()
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    let compact: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let count = compact.chars().count();
    if count <= max_chars {
        compact
    } else if max_chars > 3 {
        let mut s: String = compact.chars().take(max_chars - 3).collect();
        s.push_str("...");
        s
    } else {
        compact.chars().take(max_chars).collect()
    }
}

fn json_escaped_len(text: &str) -> usize {
    let mut n = text.len();
    for b in text.bytes() {
        n += match b {
            b'"' | b'\\' | b'\n' | b'\r' | b'\t' | 8 | 12 => 1,
            0..=31 => 5,
            _ => 0,
        };
    }
    n
}

fn enrich_ratified_proposal(
    block_id: &str,
    proposal: &str,
    main_excerpt: &str,
    snippet_limit: usize,
    max_extra_json: usize,
) -> Option<(String, usize)> {
    let prefix = format!("[prev ASSISTANT {block_id}] ");
    let max_chars = snippet_limit
        .saturating_sub(prefix.chars().count() + main_excerpt.chars().count() + 1)
        .min(800);
    let byte_budget = max_extra_json.saturating_sub(json_escaped_len(&prefix) + 2);
    let mut used = 0;
    let snippet: String = proposal.chars().take(max_chars).take_while(|ch| {
        used += json_escaped_len(ch.encode_utf8(&mut [0; 4]));
        used <= byte_budget
    }).collect();
    if snippet.is_empty() {
        return None;
    }
    let extra = json_escaped_len(&prefix) + json_escaped_len(&snippet) + 2;
    Some((format!("{prefix}{snippet}\n{main_excerpt}"), extra))
}

fn enrich_window_with_neighbors(
    blocks: &[(String, String, String)],
    block_idx: usize,
    main_excerpt: &str,
    selected_blocks: &HashSet<usize>,
    snippet_limit: usize,
    max_extra_json: usize,
) -> Option<(String, usize)> {
    let main_chars = main_excerpt.chars().count();
    let char_headroom = snippet_limit.saturating_sub(main_chars);
    if char_headroom < 48 || max_extra_json < 56 {
        return None;
    }

    let prev_block = block_idx
        .checked_sub(1)
        .filter(|i| !selected_blocks.contains(i))
        .and_then(|i| blocks.get(i));
    let next_block = Some(block_idx + 1)
        .filter(|i| !selected_blocks.contains(i))
        .and_then(|i| blocks.get(i));
    let neighbor_slots = usize::from(prev_block.is_some()) + usize::from(next_block.is_some());
    if neighbor_slots == 0 {
        return None;
    }
    let effective_headroom = char_headroom.min(max_extra_json);
    let per_neighbor = ((effective_headroom / neighbor_slots).min(220)).saturating_sub(24);
    if per_neighbor < 20 {
        return None;
    }

    let mut pieces = Vec::new();
    if let Some((bid, role, content)) = prev_block {
        let snippet = truncate_chars(content, per_neighbor);
        if !snippet.is_empty() {
            pieces.push(format!(
                "[prev {} {}] {}",
                speaker_tag(role).trim_matches(['[', ']']),
                bid,
                snippet
            ));
        }
    }
    pieces.push(main_excerpt.to_string());
    if let Some((bid, role, content)) = next_block {
        let snippet = truncate_chars(content, per_neighbor);
        if !snippet.is_empty() {
            pieces.push(format!(
                "[next {} {}] {}",
                speaker_tag(role).trim_matches(['[', ']']),
                bid,
                snippet
            ));
        }
    }
    if pieces.len() <= 1 {
        return None;
    }
    let combined = pieces.join("\n");
    if combined.chars().count() > snippet_limit {
        return None;
    }
    let delta_json = json_escaped_len(&combined).saturating_sub(json_escaped_len(main_excerpt));
    if delta_json > max_extra_json {
        return None;
    }
    Some((combined, delta_json))
}

struct CandidateWindow {
    window: SearchWindow,
    term_ids: Vec<usize>,
    block_idx: usize,
}

struct ScoredDoc {
    session_id: String,
    title: String,
    date: String,
    event_at: Option<String>,
    event_sort_ts: Option<chrono::DateTime<chrono::Utc>>,
    path: String,
    view_used: String,
    hybrid_score: f64,
    lexical_only_score: f64,
    has_direct_lexical_hit: bool,
    matched_term_ids: HashSet<usize>,
    has_rare_user_hit: bool,
    in_window: bool,
    by_meaning: bool,
    matched_facts: Vec<SessionFact>,
    linked_facts: Vec<(SessionFact, Vec<String>)>,
    ratified_predecessors: HashMap<usize, usize>,
    blocks_brief: Vec<(String, String, String)>,
    candidates: Vec<CandidateWindow>,
}

struct HitFlag<'a> {
    block: &'a str,
    status: FlagStatus,
    prefix: String,
}

type HitFlags<'a> = HashMap<&'a str, Vec<HitFlag<'a>>>;

/// Labels for user blocks that were the evidence of a revised or retired rule version, as
/// (session id, block id, status, prefix), so old words are not taken as today's rule.
/// Current rules need no label: they are shown at the top of every session.
fn rule_version_labels(meta: &IndexMeta) -> Vec<(String, String, FlagStatus, String)> {
    let session_of: HashMap<String, &str> = meta
        .sessions
        .iter()
        .map(|s| (s.raw_rel_path.replace('\\', "/"), s.session_id.as_str()))
        .collect();
    let mut labels = Vec::new();
    let mut push = |source: &str, status: FlagStatus, prefix: String| {
        let Some((path, blocks)) = parse_source_ref_blocks(source) else { return };
        if let (Some(session), Some(block)) = (session_of.get(&path), blocks.last()) {
            labels.push((session.to_string(), block.clone(), status, prefix));
        }
    };
    for old in &meta.retired_rules {
        let current = meta.rules.iter().find(|rule| rule.id == old.id);
        if current.is_some_and(|rule| rule.source_ref == old.source_ref) {
            continue; // The same words still back the current version.
        }
        let state = current.map_or("已撤销".to_string(), |rule| format!("已被 v{} 取代", rule.version));
        let day = old.retired_at.get(..10).unwrap_or(&old.retired_at);
        let prefix = format!("[SUPERSEDED 规则 {} v{} {state}（{day}）· 不是现行要求] ", old.id, old.version);
        push(&old.source_ref, FlagStatus::Superseded, prefix);
    }
    labels
}

fn label_hit(hit: &mut SearchHit, flags: &HitFlags<'_>) -> Vec<usize> {
    let Some(labels) = flags.get(hit.session_id.as_str()) else {
        return vec![0; hit.windows.len()];
    };
    let mut prefixes = vec![String::new(); hit.windows.len()];
    let mut first = usize::MAX;
    for label in labels {
        let prev = format!("[prev USER {}] ", label.block);
        let next = format!("[next USER {}] ", label.block);
        let matches: Vec<_> = hit.windows.iter().enumerate().filter_map(|(index, window)| {
            (window.block_id == label.block || window.excerpt.lines().any(|line| {
                line.starts_with(&prev) || line.starts_with(&next)
            })).then_some(index)
        }).collect();
        for &index in &matches {
            if index < first {
                hit.flag_status = Some(label.status);
                first = index;
            }
            if let Some(prefix) = prefixes.get_mut(index) {
                prefix.push_str(&label.prefix);
            }
        }
    }
    hit.windows.iter_mut().zip(prefixes).map(|(window, prefix)| {
        window.excerpt.insert_str(0, &prefix);
        prefix.len()
    }).collect()
}

fn label_hits_within_budget(result: &mut SearchResult, flags: &HitFlags<'_>, budget: usize) -> Result<()> {
    let prefixes: Vec<_> = result.hits.iter_mut().chain(&mut result.partial_hits)
        .flat_map(|hit| label_hit(hit, flags)).collect();
    let mut excess = serde_json::to_vec(result)?.len().saturating_sub(budget);
    if excess == 0 {
        return Ok(());
    }
    // The assembly budget estimates non-window fields. Reconcile against the actual JSON,
    // preserving prefixes and keeping the original order.
    let mut windows: Vec<_> = result.hits.iter_mut().chain(&mut result.partial_hits)
        .flat_map(|hit| &mut hit.windows).zip(prefixes).collect();
    windows.sort_by_key(|(window, prefix)| std::cmp::Reverse(window.excerpt.len() - prefix));
    for (window, prefix) in windows {
        let old_len = json_escaped_len(&window.excerpt[prefix..]);
        let mut allowed = old_len.saturating_sub(excess);
        let mut end = prefix;
        for ch in window.excerpt[prefix..].chars() {
            let cost = json_escaped_len(ch.encode_utf8(&mut [0; 4]));
            if cost > allowed {
                break;
            }
            allowed -= cost;
            end += ch.len_utf8();
        }
        excess = excess.saturating_sub(json_escaped_len(&window.excerpt[end..]));
        window.excerpt.truncate(end);
        if excess == 0 {
            result.truncated_windows = true;
            return Ok(());
        }
    }
    // Fixed fields alone exceed the budget: degrade (all excerpts already cut) instead of
    // failing the whole search; the caller still gets statuses, sources and quotes.
    result.truncated_windows = true;
    Ok(())
}

fn rank_docs(scored: &mut [ScoredDoc], limit: usize) {
    // Equal scores (sessions listed by time alone) go newest first.
    let by_score = |a: &ScoredDoc, b: &ScoredDoc| {
        b.hybrid_score
            .total_cmp(&a.hybrid_score)
            .then(b.event_sort_ts.cmp(&a.event_sort_ts))
            .then(a.session_id.cmp(&b.session_id))
    };
    scored.sort_by(by_score);
    if scored.len() <= limit {
        return;
    }

    let mut lexical: Vec<_> = scored
        .iter()
        .filter(|doc| doc.has_direct_lexical_hit)
        .collect();
    lexical.sort_by(|a, b| {
        b.lexical_only_score
            .total_cmp(&a.lexical_only_score)
            .then(a.session_id.cmp(&b.session_id))
    });
    let floor: HashSet<_> = lexical
        .into_iter()
        .take(limit.div_ceil(2))
        .map(|doc| doc.session_id.clone())
        .collect();
    let mut first_page = floor.clone();
    for doc in scored.iter() {
        if first_page.len() == limit {
            break;
        }
        first_page.insert(doc.session_id.clone());
    }
    scored.sort_by(|a, b| {
        first_page
            .contains(&b.session_id)
            .cmp(&first_page.contains(&a.session_id))
            .then_with(|| by_score(a, b))
    });

    // Same-topic latest-user-update protection (tail slot `limit - 1`):
    // if a newer session outside top-K shares a rare topic anchor (or >=2 query terms) in a
    // user block, keep it in the last slot so brief recent corrections survive older verbosity.
    if limit >= 2 {
        let max_top_ts = scored[..limit]
            .iter()
            .filter(|doc| doc.has_direct_lexical_hit)
            .filter_map(|d| d.event_sort_ts)
            .max();
        let best_newer = scored[limit..]
            .iter()
            .enumerate()
            .filter(|(_, d)| {
                d.has_rare_user_hit
                    && d.event_sort_ts.is_some()
                    && max_top_ts.is_none_or(|top| d.event_sort_ts.unwrap() > top)
            })
            .max_by(|(_, a), (_, b)| {
                a.event_sort_ts
                    .cmp(&b.event_sort_ts)
                    .then_with(|| a.hybrid_score.total_cmp(&b.hybrid_score))
            })
            .map(|(offset, _)| limit + offset);
        let replace = scored[..limit]
            .iter()
            .rposition(|doc| !floor.contains(&doc.session_id) && !doc.in_window);
        if let (Some(newer_idx), Some(replace)) = (best_newer, replace) {
            scored.swap(replace, newer_idx);
            scored[replace..limit].rotate_left(1);
            scored[limit..].sort_by(by_score);
        }
    }
}

fn assemble_ranked_hits(
    mut scored: Vec<ScoredDoc>,
    max_windows: usize,
    snippet_limit: usize,
    block_idf: &[f64],
    total_json_budget: usize,
    flags: &HitFlags<'_>,
    clock: &Clock,
) -> (Vec<SearchHit>, bool) {
    // Reserve fixed serialized JSON overhead for envelope, hit headers, facts, and compact
    // session-level chronology so total compact JSON reliably stays inside `total_json_budget`.
    let mut used_json = 320usize;
    for doc in &scored {
        used_json += 220 + doc.session_id.len() + doc.title.len() + doc.path.len();
        used_json += 130; // one session-level chronology entry
        if let Some(labels) = flags.get(doc.session_id.as_str()) {
            used_json += ",\"flag_status\":\"superseded\"".len();
            for label in labels {
                let windows = doc.candidates.iter()
                    .filter(|candidate| candidate.window.block_id == label.block)
                    .count().clamp(1, max_windows);
                used_json += windows * json_escaped_len(&label.prefix);
            }
        }
        for fact in doc.matched_facts.iter().chain(doc.linked_facts.iter().map(|(fact, _)| fact)) {
            // Facts can appear on both the hit and the top-level response.
            used_json += 2 * (serde_json::to_vec(fact).map_or(140, |json| json.len()) + 1);
        }
    }

    let window_json_cost = |w: &SearchWindow| -> usize { 215 + json_escaped_len(&w.excerpt) };

    let mut selected_indices: Vec<Vec<usize>> = vec![Vec::new(); scored.len()];
    let mut covered_terms: HashSet<usize> = HashSet::new();
    let mut truncated_windows = false;
    let total_available_windows: usize = scored.iter().map(|d| d.candidates.len()).sum();

    // Pass 1 (Guaranteed Breadth): every returned hit gets its #1 primary window first.
    let remaining_hits_with_cand = scored.iter().filter(|d| !d.candidates.is_empty()).count();
    let per_hit_floor = if remaining_hits_with_cand > 0 {
        total_json_budget
            .saturating_sub(used_json)
            .checked_div(remaining_hits_with_cand)
            .unwrap_or(280)
            .saturating_sub(215)
            .max(200)
    } else {
        snippet_limit
    };
    for d_idx in 0..scored.len() {
        if scored[d_idx].candidates.is_empty() {
            continue;
        }
        let mut best_w_idx = 0usize;
        let mut best_gain = -1.0_f64;
        for (w_idx, cand) in scored[d_idx].candidates.iter().enumerate() {
            let new_idf: f64 = cand
                .term_ids
                .iter()
                .filter(|t| !covered_terms.contains(t))
                .map(|&t| block_idf.get(t).copied().unwrap_or(1.0))
                .sum();
            let gain = cand.window.score + new_idf * 1.25;
            if gain > best_gain {
                best_gain = gain;
                best_w_idx = w_idx;
            }
        }
        let cost = window_json_cost(&scored[d_idx].candidates[best_w_idx].window);
        if used_json + cost > total_json_budget
            && scored[d_idx].candidates[best_w_idx]
                .window
                .excerpt
                .chars()
                .count()
                > per_hit_floor
        {
            let shrunk = truncate_chars(
                &scored[d_idx].candidates[best_w_idx].window.excerpt,
                per_hit_floor,
            );
            scored[d_idx].candidates[best_w_idx].window.excerpt = shrunk;
            truncated_windows = true;
        }
        let final_cost = window_json_cost(&scored[d_idx].candidates[best_w_idx].window);
        selected_indices[d_idx].push(best_w_idx);
        used_json += final_cost;
        for &t in &scored[d_idx].candidates[best_w_idx].term_ids {
            covered_terms.insert(t);
        }
    }

    // Pass 2 (Primary Neighbor Context FIRST): give every primary window readable `[prev]`/`[next]`
    // turns before spending remaining budget on secondary windows.
    for d_idx in 0..scored.len() {
        let headroom = total_json_budget.saturating_sub(used_json);
        if headroom < 80 {
            break;
        }
        let Some(&w_idx) = selected_indices[d_idx].first() else {
            continue;
        };
        let selected_blocks: HashSet<usize> = selected_indices[d_idx]
            .iter()
            .map(|&idx| scored[d_idx].candidates[idx].block_idx)
            .collect();
        let b_idx = scored[d_idx].candidates[w_idx].block_idx;
        let main_exc = scored[d_idx].candidates[w_idx].window.excerpt.clone();
        let doc = &scored[d_idx];
        let enriched = doc.ratified_predecessors.get(&b_idx)
            .and_then(|&i| doc.blocks_brief.get(i))
            .and_then(|(id, _, proposal)| enrich_ratified_proposal(id, proposal, &main_exc, snippet_limit, headroom))
            .or_else(|| enrich_window_with_neighbors(
                &doc.blocks_brief, b_idx, &main_exc, &selected_blocks, snippet_limit, headroom.min(520),
            ));
        if let Some((enriched, delta_json)) = enriched {
            scored[d_idx].candidates[w_idx].window.excerpt = enriched;
            used_json += delta_json;
        }
    }

    // Pass 3 (Complementary Secondary Windows): fill remaining budget with distinct secondary
    // windows across sessions prioritizing newly covered query terms.
    for round in 1..max_windows {
        loop {
            let mut best_choice: Option<(usize, usize, f64)> = None;
            for (d_idx, doc) in scored.iter().enumerate() {
                if selected_indices[d_idx].len() != round {
                    continue;
                }
                for (w_idx, cand) in doc.candidates.iter().enumerate() {
                    if selected_indices[d_idx].contains(&w_idx) {
                        continue;
                    }
                    let cost = window_json_cost(&cand.window);
                    if used_json + cost > total_json_budget {
                        continue;
                    }
                    let new_idf: f64 = cand
                        .term_ids
                        .iter()
                        .filter(|t| !covered_terms.contains(t))
                        .map(|&t| block_idf.get(t).copied().unwrap_or(1.0))
                        .sum();
                    let gain = cand.window.score + new_idf * 1.5;
                    if best_choice.as_ref().is_none_or(|(_, _, bg)| gain > *bg) {
                        best_choice = Some((d_idx, w_idx, gain));
                    }
                }
            }
            let Some((d_idx, w_idx, _)) = best_choice else {
                break;
            };
            let cost = window_json_cost(&scored[d_idx].candidates[w_idx].window);
            selected_indices[d_idx].push(w_idx);
            used_json += cost;
            for &t in &scored[d_idx].candidates[w_idx].term_ids {
                covered_terms.insert(t);
            }
        }
        if used_json >= total_json_budget {
            break;
        }
    }

    // Pass 3b (Optional Secondary Neighbor Enrichment if spare budget remains):
    for round in 1..max_windows {
        for d_idx in 0..scored.len() {
            let headroom = total_json_budget.saturating_sub(used_json);
            if headroom < 90 {
                break;
            }
            let Some(&w_idx) = selected_indices[d_idx].get(round) else {
                continue;
            };
            let selected_blocks: HashSet<usize> = selected_indices[d_idx]
                .iter()
                .map(|&idx| scored[d_idx].candidates[idx].block_idx)
                .collect();
            let b_idx = scored[d_idx].candidates[w_idx].block_idx;
            let main_exc = scored[d_idx].candidates[w_idx].window.excerpt.clone();
            let doc = &scored[d_idx];
            let enriched = doc
                .ratified_predecessors
                .get(&b_idx)
                .and_then(|&i| doc.blocks_brief.get(i))
                .and_then(|(id, _, proposal)| {
                    enrich_ratified_proposal(id, proposal, &main_exc, snippet_limit, headroom)
                })
                .or_else(|| {
                    enrich_window_with_neighbors(
                        &doc.blocks_brief,
                        b_idx,
                        &main_exc,
                        &selected_blocks,
                        snippet_limit,
                        headroom.min(320),
                    )
                });
            if let Some((enriched, delta_json)) = enriched {
                scored[d_idx].candidates[w_idx].window.excerpt = enriched;
                used_json += delta_json;
            }
        }
    }

    let mut total_selected = 0usize;
    let mut hits = Vec::with_capacity(scored.len());
    for (d_idx, doc) in scored.into_iter().enumerate() {
        let mut chosen_pos: Vec<usize> = selected_indices[d_idx].clone();
        if chosen_pos.len() < doc.candidates.len() {
            truncated_windows = true;
        }
        chosen_pos.sort_unstable();
        let mut windows = Vec::with_capacity(chosen_pos.len());
        for (i, mut cand) in doc.candidates.into_iter().enumerate() {
            if chosen_pos.binary_search(&i).is_ok() {
                // The excerpt may carry neighbouring turns written on other days; resolve only
                // this message's own words, against its own date.
                let own = doc.blocks_brief.get(cand.block_idx).map(|(_, _, content)| content.as_str());
                if let (true, Some(said), Some(own)) = (clock.annotate, clock.date_of(&cand.window.timestamp), own) {
                    let mut seen = HashSet::new();
                    let notes: Vec<_> = temporal::mentions(own, said)
                        .iter()
                        .filter(|m| cand.window.excerpt.contains(m.text.as_str()))
                        .map(|m| clock.note(m))
                        .filter(|note| seen.insert((note.text.clone(), note.date.clone())))
                        .take(4)
                        .collect();
                    let cost = serde_json::to_vec(&notes).map_or(usize::MAX, |j| j.len() + 10);
                    if !notes.is_empty() && used_json.saturating_add(cost) <= total_json_budget {
                        used_json += cost;
                        cand.window.dates = notes;
                    }
                }
                windows.push(cand.window);
            }
        }
        windows.sort_by(|a, b| {
            b.score
                .total_cmp(&a.score)
                .then(a.start_line.cmp(&b.start_line))
        });
        total_selected += windows.len();
        let mut matched_facts = doc.matched_facts;
        for (fact, blocks) in doc.linked_facts {
            if windows.iter().any(|window| blocks.contains(&window.block_id)) {
                matched_facts.push(fact);
            }
        }
        hits.push(SearchHit {
            session_id: doc.session_id,
            title: doc.title,
            date: doc.date,
            event_at: doc.event_at,
            view_used: doc.view_used,
            path: doc.path,
            score: doc.hybrid_score,
            windows,
            matched_facts,
            flag_status: None,
            by_meaning: doc.by_meaning,
        });
    }
    if total_selected < total_available_windows && snippet_limit > 0 {
        truncated_windows = true;
    }
    (hits, truncated_windows)
}

fn build_chronology(hits: &[SearchHit], clock: &Clock) -> Vec<ChronologyEntry> {
    // Emit one compact chronology entry per hit (using the hit's latest matched window or
    // session timestamp), keeping chronology concise and never bloating tool output.
    let mut rows: Vec<(Option<chrono::DateTime<chrono::Utc>>, String, usize, ChronologyEntry)> =
        Vec::with_capacity(hits.len());
    for (h_idx, hit) in hits.iter().enumerate() {
        let sess_ts = hit
            .event_at
            .as_deref()
            .and_then(crate::storage::parse_flexible_timestamp)
            .or_else(|| crate::storage::parse_flexible_timestamp(&hit.date));
        let mut best_row: Option<(Option<chrono::DateTime<chrono::Utc>>, String, usize, String, &'static str)> = None;
        for (w_idx, win) in hit.windows.iter().enumerate() {
            let msg_ts = crate::storage::parse_flexible_timestamp(&win.timestamp);
            let (ts, src, date_str) = if let Some(t) = msg_ts {
                (Some(t), "message", win.timestamp.clone())
            } else {
                (
                    sess_ts,
                    "session",
                    hit.event_at.clone().unwrap_or_else(|| hit.date.clone()),
                )
            };
            let replace = best_row.as_ref().is_none_or(|cur| {
                ts.cmp(&cur.0)
                    .then_with(|| date_str.cmp(&cur.1))
                    .is_gt()
            });
            if replace {
                best_row = Some((ts, date_str, w_idx, win.block_id.clone(), src));
            }
        }
        let (ts, date_str, w_idx, block_id, src) = best_row.unwrap_or_else(|| {
            (
                sess_ts,
                hit.event_at.clone().unwrap_or_else(|| hit.date.clone()),
                0,
                String::new(),
                "session",
            )
        });
        rows.push((
            ts,
            date_str.clone(),
            h_idx,
            ChronologyEntry {
                hit: h_idx,
                window: w_idx,
                session_id: hit.session_id.clone(),
                block_id,
                days_ago: ts.filter(|_| clock.annotate).map(|t| clock.days_ago(temporal::local_date(t, clock.tz))),
                date: date_str,
                time_source: src.into(),
            },
        ));
    }
    rows.sort_by(|a, b| {
        b.0.cmp(&a.0)
            .then_with(|| b.1.cmp(&a.1))
            .then_with(|| a.2.cmp(&b.2))
    });
    rows.into_iter().map(|(_, _, _, entry)| entry).collect()
}

pub fn search_memory(store: &ProjectStore, request: &SearchRequest) -> Result<SearchResult> {
    validate_options(&request.role, &request.view)?;
    if !matches!(request.mode.as_str(), "all" | "any") {
        bail!("无效的检索 mode: {}", request.mode);
    }
    if !matches!(request.group_by.as_str(), "relevance" | "session") {
        bail!("无效的检索 group_by: {}", request.group_by);
    }
    if !matches!(request.time.as_str(), "auto" | "off") {
        bail!("无效的检索 time: {}", request.time);
    }
    if !matches!(request.vector.as_str(), "auto" | "off") {
        bail!("无效的检索 vector: {}", request.vector);
    }
    let (now, tz) = request.clock.unwrap_or_else(|| (temporal::now(), temporal::zone()));
    let today = temporal::local_date(now, tz);
    let time_words = if request.time == "auto" {
        temporal::mentions(&request.query, today)
    } else {
        Vec::new()
    };
    let lexical_text = without_time_words(&request.query, &time_words);
    // Nothing but time words ("what did I do last week"): list that time's sessions by date.
    let time_only = !time_words.is_empty() && lexical_text.is_none();
    let clock = Clock {
        tz,
        today,
        windows: time_words.iter().take(MAX_TIME_WORDS).map(|m| m.span.widened()).collect(),
        annotate: request.time == "auto",
    };
    let query = Query::new(lexical_text.as_deref().unwrap_or(&request.query), request.mode == "all")?;
    let aliases = if request.include_facts {
        topic_aliases(&store.load_topics_registry(), &query)
    } else {
        Vec::new()
    };
    let range = date_range(request.since.as_deref(), request.until.as_deref())?;
    let meta = store.load_index_meta()?;
    let rule_labels = rule_version_labels(&meta);
    let mut ratified_sources = HashMap::<String, HashSet<(String, String)>>::new();
    if request.role == "all" {
        let sources = meta.rules.iter().map(|rule| &rule.source_ref)
            .chain(meta.retired_rules.iter().map(|rule| &rule.source_ref));
        for (path, ids) in sources.filter_map(|source| parse_source_ref_blocks(source)) {
            if let Ok([proposal, user]) = <[String; 2]>::try_from(ids) {
                ratified_sources.entry(path).or_default().insert((proposal, user));
            }
        }
    }
    let eligible: HashSet<_> = meta
        .sessions
        .iter()
        .filter(|s| in_range(s, range))
        .map(|s| s.session_id.clone())
        .collect();
    let mut documents = Vec::new();
    let mut df = vec![0usize; query.terms.len()];
    let mut entity_df = vec![0usize; query.terms.len()];
    let mut block_df = vec![0usize; query.terms.len()];
    let mut total_length = 0usize;
    let mut block_count = 0usize;
    let mut block_length = 0usize;

    for entry in meta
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
            .filter(|(b, _)| b.role != NOTICE && (request.role == "all" || request.role == b.role))
            .map(|(block, span)| {
                let terms = Terms::new(&block.content, &query);
                let end_line = span.line + block.content.lines().count();
                block_count += 1;
                block_length += terms.length;
                for &id in terms.counts.keys() {
                    block_df[id] += 1;
                }
                (block, terms, span.line, end_line)
            })
            .collect();
        let (metadata, entity_terms) = if request.role == "assistant" {
            (Terms::default(), HashSet::new())
        } else {
            (
                Terms::new(&entry.title, &query),
                entry.entities.iter().flat_map(|entity| term_ids(entity, &query)).collect(),
            )
        };
        let in_window = !clock.windows.is_empty() && blocks.iter().any(|(b, _, _, _)| clock.block_in_window(b));
        let mut doc = Document {
            entry,
            path,
            blocks,
            metadata,
            entity_terms,
            counts: HashMap::new(),
            length: 0,
            phrase_bonus: 0.0,
            in_window,
        };
        for (block, terms, _, _) in &doc.blocks {
            let weight = weight(&request.role, &block.role);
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
        for id in doc
            .counts
            .keys()
            .chain(doc.metadata.counts.keys())
            .chain(&doc.entity_terms)
            .copied()
            .collect::<HashSet<_>>()
        {
            entity_df[id] += 1;
        }
        documents.push(doc);
    }

    // Every Chinese word (two characters or more) of the query is absent from this memory: the
    // memory speaks another language on this topic, which keywords cannot bridge.
    let cjk_terms: Vec<usize> = query
        .terms
        .iter()
        .filter(|(term, _)| term.chars().count() >= 2 && term.chars().all(is_cjk))
        .map(|(_, &id)| id)
        .collect();
    let cross_language = !cjk_terms.is_empty() && cjk_terms.iter().all(|&id| df[id] == 0);
    let scanned = documents.len();
    let doc_idf: Vec<f64> = df
        .into_iter()
        .map(|n| inverse_document_frequency(scanned, n))
        .collect();
    let entity_idf: Vec<_> = entity_df.into_iter()
        .map(|n| inverse_document_frequency(scanned, n))
        .collect();
    let block_idf: Vec<f64> = block_df
        .into_iter()
        .map(|n| inverse_document_frequency(block_count, n))
        .collect();
    let average = total_length as f64 / scanned.max(1) as f64;
    let average_block = block_length as f64 / block_count.max(1) as f64;
    let snippet_limit = request.snippet_chars.clamp(1, 60_000);
    let q_len = query.terms.len();

    let mut exact_scored = Vec::new();
    let mut partial_scored = Vec::new();
    let mut window_docs: Vec<Document> = Vec::new();
    let mut unmatched_docs: Vec<Document> = Vec::new();

    for mut doc in documents {
        let doc_bm25 = score(doc.counts.iter().map(|(&id, &v)| (id, v)), doc.length, average, &doc_idf);

        let mut candidates = Vec::new();
        let mut has_rare_user_hit = false;
        for (b_idx, (block, terms, start_line, end_line)) in doc.blocks.iter().enumerate() {
            if terms.hits.is_empty() {
                continue;
            }
            let w = weight(&request.role, &block.role);
            let blk_bm25 = block_score(terms, average_block, &block_idf, w);
            let total_chars = block.content.chars().count();
            let picked = pick_block_centers(&terms.hits, total_chars, &block_idf, snippet_limit);
            for (center, term_ids) in picked {
                let win_score = window_score(blk_bm25, term_ids.len(), q_len, terms.phrase, w);
                if block.role == "user"
                    && (term_ids.len() >= 2
                        || term_ids
                            .iter()
                            .any(|&t| block_idf.get(t).copied().unwrap_or(0.0) >= 1.0))
                {
                    has_rare_user_hit = true;
                }
                let anchor_offset = block.content[..center.byte_pos]
                    .bytes()
                    .filter(|&b| b == b'\n')
                    .count();
                let anchor_line = start_line + 1 + anchor_offset;
                let excerpt = excerpt_at_char(&block.content, center.char_pos, snippet_limit);
                candidates.push(CandidateWindow {
                    window: SearchWindow {
                        block_id: block.block_id.clone(),
                        speaker_tag: speaker_tag(&block.role).into(),
                        role: block.role.clone(),
                        timestamp: block.timestamp.clone(),
                        start_line: *start_line,
                        end_line: *end_line,
                        anchor_line,
                        score: win_score,
                        excerpt,
                        dates: Vec::new(),
                    },
                    term_ids,
                    block_idx: b_idx,
                });
            }
        }
        candidates.sort_by(|a, b| {
            b.window
                .score
                .total_cmp(&a.window.score)
                .then(a.window.start_line.cmp(&b.window.start_line))
        });
        let best_w = candidates.first().map_or(0.0, |c| c.window.score);
        let second_w = candidates.get(1).map_or(0.0, |c| c.window.score);
        let coverage_bonus = doc.counts.len() as f64 / q_len as f64 * 1.5;
        // Entity matches can discover sessions and break close ties. Raw block BM25,
        // phrase bonuses and lexical coverage are independent of entity counts.
        let entity_boost = (0.15
            * entity_idf
                .iter()
                .enumerate()
                .filter(|(id, _)| doc.entity_terms.contains(id))
                .map(|(_, idf)| idf)
                .sum::<f64>())
        .min(0.35);
        let lexical_only_score =
            best_w + 0.25 * second_w + 0.30 * doc_bm25 + doc.phrase_bonus + coverage_bonus;
        let has_direct_lexical_hit = !candidates.is_empty();
        let mut matched_term_ids: HashSet<_> = doc
            .counts
            .keys()
            .chain(doc.metadata.counts.keys())
            .chain(&doc.entity_terms)
            .copied()
            .collect();
        let event_sort_ts = doc.entry.event_time();
        let raw_path = doc.entry.raw_rel_path.replace('\\', "/");
        let mut matched_facts = Vec::new();
        let mut linked_facts = Vec::new();
        let lexical_blocks: HashSet<_> = candidates.iter().map(|c| c.block_idx).collect();
        let positions: HashMap<_, _> = doc
            .blocks
            .iter()
            .enumerate()
            .map(|(i, (block, _, _, _))| (block.block_id.as_str(), i))
            .collect();
        let mut ratified_predecessors = HashMap::new();
        if let Some(sources) = ratified_sources.get(&raw_path) {
            for (proposal, user) in sources {
                if let (Some(&a), Some(&u)) = (positions.get(proposal.as_str()), positions.get(user.as_str())) {
                    if a < u {
                        let nearest = ratified_predecessors.entry(u).or_insert(a);
                        *nearest = (*nearest).max(a);
                    }
                }
            }
        }
        let mut fact_blocks = BTreeMap::<usize, HashSet<usize>>::new();
        for fact in std::mem::take(&mut doc.entry.key_facts) {
            let Some((path, ids)) = parse_source_ref_blocks(&fact.source_ref) else {
                continue;
            };
            if path != raw_path {
                continue;
            }
            // The final block is the user's confirmation for a composite source.
            let Some(&block_idx) = ids.last().and_then(|id| positions.get(id.as_str())) else {
                continue;
            };
            if let [proposal, _] = ids.as_slice() {
                if let Some(&a) = positions.get(proposal.as_str()).filter(|&&a| a < block_idx) {
                    let nearest = ratified_predecessors.entry(block_idx).or_insert(a);
                    *nearest = (*nearest).max(a);
                }
            }
            if !request.include_facts {
                continue;
            }
            let terms = fact_query_terms(&fact, &query, &aliases);
            if terms.is_empty() {
                if ids.len() == 2
                    && ids.iter().any(|id| {
                        positions
                            .get(id.as_str())
                            .is_some_and(|i| lexical_blocks.contains(i))
                    })
                {
                    linked_facts.push((fact, ids));
                }
                continue;
            }
            matched_term_ids.extend(&terms);
            fact_blocks.entry(block_idx).or_default().extend(terms);
            matched_facts.push(fact);
        }
        // A session inside the query's time window is listed even when no keyword matches
        // ("the milestone I mentioned four weeks ago" vs "signed my first client"), opening on
        // its first user message.
        let window_only = matched_term_ids.is_empty() || time_only;
        if window_only && !doc.in_window {
            if !time_only {
                unmatched_docs.push(doc);
            }
            continue;
        }
        // Strict `--mode all` keeps its meaning; time alone does not satisfy it.
        if window_only && !time_only && query.require_all {
            continue;
        }
        if window_only {
            window_docs.push(doc);
            continue;
        }
        let is_exact = query.matches(matched_term_ids.len());
        // Metadata can add a bounded ranking boost and point to a transcript block.
        // The transcript is the sole source of window text.
        let fact_boost = fact_blocks.values().map(HashSet::len).sum::<usize>().min(3) as f64;
        for (block_idx, term_ids) in fact_blocks {
            if lexical_blocks.contains(&block_idx) {
                continue;
            }
            let (block, _, start_line, end_line) = &doc.blocks[block_idx];
            let mut term_ids: Vec<_> = term_ids.into_iter().collect();
            term_ids.sort_unstable();
            candidates.push(CandidateWindow {
                window: SearchWindow {
                    block_id: block.block_id.clone(),
                    role: block.role.clone(),
                    speaker_tag: speaker_tag(&block.role).into(),
                    timestamp: block.timestamp.clone(),
                    start_line: *start_line,
                    end_line: *end_line,
                    anchor_line: start_line + 1,
                    score: term_ids.len().min(3) as f64,
                    excerpt: excerpt_at_char(&block.content, 0, snippet_limit),
                    dates: Vec::new(),
                },
                term_ids,
                block_idx,
            });
        }
        let title_boost = 0.35 * doc.metadata.counts.len() as f64 / q_len as f64;
        let hybrid_score = lexical_only_score + title_boost + entity_boost + fact_boost;
        let blocks_brief: Vec<(String, String, String)> = doc
            .blocks
            .into_iter()
            .map(|(b, _, _, _)| (b.block_id, b.role, b.content))
            .collect();

        let sdoc = ScoredDoc {
            session_id: doc.entry.session_id,
            title: doc.entry.title,
            date: doc.entry.date,
            event_at: doc.entry.event_at,
            event_sort_ts,
            view_used: view_used(&doc.path).into(),
            path: doc.path,
            hybrid_score,
            lexical_only_score,
            has_direct_lexical_hit,
            matched_term_ids,
            has_rare_user_hit,
            in_window: doc.in_window,
            by_meaning: false,
            matched_facts,
            linked_facts,
            ratified_predecessors,
            blocks_brief,
            candidates,
        };
        if is_exact {
            exact_scored.push(sdoc);
        } else if query.require_all {
            partial_scored.push(sdoc);
        }
    }

    let limit = request.limit.clamp(1, 50);
    let in_window_lexical = exact_scored.iter().filter(|d| d.in_window).count();
    let keyword_sessions = exact_scored.len();
    let top = exact_scored.iter().map(|d| d.hybrid_score).fold(0.0, f64::max);
    // Time is a prior, not a filter (docs/TIMELINE.md): sessions in the window gain half of this
    // search's best keyword score. A strong keyword hit outside the window can still lead, which
    // multi-point questions ("compared to a few months ago") and requests ("tonight") need.
    if !clock.windows.is_empty() && !time_only {
        let top_lexical = exact_scored.iter().map(|d| d.lexical_only_score).fold(0.0, f64::max);
        for doc in exact_scored.iter_mut().filter(|d| d.in_window) {
            doc.hybrid_score += TIME_PRIOR * top;
            doc.lexical_only_score += TIME_PRIOR * top_lexical;
        }
    }
    rank_docs(&mut exact_scored, limit);
    let reason = if request.vector != "auto" || time_only || query.require_all {
        None
    } else if cross_language {
        Some("cross_language")
    } else if keyword_sessions < 3 {
        Some("few_hits")
    } else {
        None
    };
    let mut vector = None;
    if let Some(reason) = reason {
        let (note, back) =
            vector_fallback(store, request, reason, &mut exact_scored, window_docs, unmatched_docs, limit, snippet_limit);
        vector = Some(note);
        window_docs = back;
    }
    // Keyword-less sessions inside the window that vectors did not rank: listed when they all fit
    // on one page; a wide window ("last year") would otherwise bury the keyword hits, and
    // `list --since/--until` covers that case. A query of only time words lists them all.
    let listed_by_time_only = if time_only || window_docs.len() <= limit { window_docs.len() } else { 0 };
    if listed_by_time_only > 0 {
        let score = if time_only { 0.0 } else { TIME_PRIOR * top };
        exact_scored.extend(window_docs.into_iter().filter_map(|doc| {
            let first = doc.blocks.iter().position(|(b, ..)| b.role == "user").or((!doc.blocks.is_empty()).then_some(0))?;
            Some(doc_from_block(doc, first, snippet_limit, score, false))
        }));
        rank_docs(&mut exact_scored, limit);
    }
    let page = request.page.max(1);
    let offset = (page - 1).saturating_mul(limit);
    let max_windows = if request.group_by == "session" {
        1
    } else {
        request.max_windows.clamp(1, 8)
    };
    let total_json_budget = if snippet_limit <= 1_500 && limit <= 12 {
        SEARCH_JSON_BUDGET
    } else {
        SEARCH_JSON_BUDGET.max(snippet_limit + 2_000)
    };
    let time_window = (!time_words.is_empty()).then(|| TimeWindow {
        today: today.to_string(),
        mentions: time_words.iter().take(MAX_TIME_WORDS).map(|m| clock.note(m)).collect(),
        searched: clock.windows.iter().map(Span::label).collect(),
        sessions_in_window: in_window_lexical,
        listed_by_time_only,
    });
    let total_matching_sessions = exact_scored.len();

    let mut display_terms = vec![String::new(); q_len];
    let query_text = lexical_text.as_deref().unwrap_or(&request.query);
    tokenize(query_text, false, |term, pos| {
        if let Some(&id) = query.terms.get(&term) {
            if display_terms[id].is_empty() {
                let rest = &query_text[pos..];
                display_terms[id] = if rest.starts_with(is_cjk) {
                    rest.chars().take(term.chars().count()).collect()
                } else {
                    rest.chars()
                        .take_while(char::is_ascii_alphanumeric)
                        .take(24)
                        .collect()
                };
            }
        }
    });
    let unexpanded_sessions = exact_scored
        .iter()
        .skip(offset.saturating_add(limit))
        .take(12)
        .map(|doc| UnexpandedSession {
            session_id: doc.session_id.clone(),
            date: doc.date.clone(),
            title: truncate_chars(&doc.title, 32),
            matched_terms: display_terms
                .iter()
                .enumerate()
                .filter(|(id, _)| doc.matched_term_ids.contains(id))
                .map(|(_, term)| term.clone())
                .take(3)
                .collect(),
        })
        .collect();

    let mut flags = HitFlags::new();
    for (session, block, status, prefix) in &rule_labels {
        flags.entry(session.as_str()).or_default().push(HitFlag {
            block,
            status: *status,
            prefix: prefix.clone(),
        });
    }
    let mut matched_rules = Vec::new();
    if request.role != "assistant" {
        matched_rules.extend(meta.rules.into_iter().filter(|rule| {
            query.matches(Terms::new(&rule.text, &query).counts.len())
        }));
    }
    let docs: Vec<_> = exact_scored.into_iter().skip(offset).take(limit).collect();
    let partial_fallback = page == 1 && total_matching_sessions == 0 && query.require_all
        && !partial_scored.is_empty();
    let labelled = docs.iter()
        .chain(partial_scored.iter().filter(|_| partial_fallback))
        .any(|doc| flags.contains_key(doc.session_id.as_str()));
    let metadata_cost = if labelled {
        serde_json::to_vec(&matched_rules)?.len()
            + serde_json::to_vec(&unexpanded_sessions)?.len()
    } else {
        0
    } + time_window.as_ref().map_or(0, |tw| serde_json::to_vec(tw).map_or(0, |j| j.len() + 16))
        + vector.as_ref().map_or(0, |v| serde_json::to_vec(v).map_or(0, |j| j.len() + 12));
    let (hits, mut truncated_windows) = assemble_ranked_hits(
        docs,
        max_windows,
        snippet_limit,
        &block_idf,
        total_json_budget.saturating_sub(metadata_cost),
        &flags,
        &clock,
    );
    let has_more = offset.saturating_add(hits.len()) < total_matching_sessions;
    let truncated_hits = hits.len() < total_matching_sessions;
    let coverage_summary = if has_more {
        let remaining = total_matching_sessions - offset - hits.len();
        format!("命中 {total_matching_sessions} 场会话，第 {page} 页已展开 {} 场，另有 {remaining} 场未展开（可用 --page {} 翻页）", hits.len(), page + 1)
    } else if page == 1 {
        format!("命中 {total_matching_sessions} 场会话，已全部展开")
    } else {
        format!(
            "命中 {total_matching_sessions} 场会话，第 {page} 页已展开 {} 场",
            hits.len()
        )
    };

    let mut match_mode = "exact".to_string();
    let mut partial_hits = Vec::new();
    if partial_fallback {
        // Soft fallback for zero-hit `mode="all"` queries: return best partial matches without
        // breaking strict `hits` / `total_matching_sessions` semantics.
        for s in &mut partial_scored {
            s.hybrid_score += s.matched_term_ids.len() as f64 * 3.0;
        }
        let partial_limit = limit.min(5);
        rank_docs(&mut partial_scored, partial_limit);
        partial_scored.truncate(partial_limit);
        let (p_hits, p_tw) = assemble_ranked_hits(
            partial_scored,
            max_windows.min(2),
            snippet_limit,
            &block_idf,
            total_json_budget.min(8_500).saturating_sub(metadata_cost),
            &flags,
            &clock,
        );
        partial_hits = p_hits;
        truncated_windows |= p_tw;
        match_mode = "partial_fallback".into();
    }

    let mut matched_facts = Vec::new();
    for fact in hits.iter().flat_map(|hit| &hit.matched_facts) {
        if !matched_facts.contains(fact) {
            matched_facts.push(fact.clone());
            if matched_facts.len() >= 40 {
                break;
            }
        }
    }

    let chronology = if !hits.is_empty() {
        build_chronology(&hits, &clock)
    } else if !partial_hits.is_empty() {
        build_chronology(&partial_hits, &clock)
    } else {
        Vec::new()
    };

    let mut result = SearchResult {
        truncated_hits,
        truncated_windows,
        match_mode,
        hits,
        partial_hits,
        chronology,
        matched_facts,
        matched_rules,
        total_sessions_scanned: scanned,
        total_matching_sessions,
        page,
        has_more,
        coverage_summary,
        unexpanded_sessions,
        time_window,
        vector,
    };
    if labelled {
        let budget = if partial_fallback { total_json_budget.min(8_500) } else { total_json_budget };
        label_hits_within_budget(&mut result, &flags, budget)?;
    }
    Ok(result)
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
