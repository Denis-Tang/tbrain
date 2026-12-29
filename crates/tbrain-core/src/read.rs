//! Listing sessions and reading their words as stored.
use crate::storage::{
    is_safe_relative_path, parse_session_with_spans_light, render_index_markdown, IndexMeta,
    ProjectStore, SessionIndexEntry,
};
use anyhow::{bail, Result};
use chrono::NaiveDate;
use serde::{Deserialize, Serialize};
use std::cell::OnceCell;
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
    pub date: String,
    pub event_at: Option<String>,
    pub title: String,
    pub host: String,
    pub total_blocks: usize,
    pub user_blocks: usize,
    pub assistant_blocks: usize,
    pub raw_bytes: usize,
    pub user_bytes: usize,
    pub user_preview: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ReadRequest {
    pub target: String,
    pub role: String,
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

pub(crate) fn date_range(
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

pub(crate) fn in_range(
    entry: &SessionIndexEntry,
    (since, until): (Option<NaiveDate>, Option<NaiveDate>),
) -> bool {
    let date = entry.event_time().map(|t| t.date_naive());
    since.is_none_or(|min| date.is_some_and(|d| d >= min))
        && until.is_none_or(|max| date.is_some_and(|d| d <= max))
}

pub(crate) fn read_file(store: &ProjectStore, path: &str) -> Result<String> {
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
            let (parsed, _) = parse_session_with_spans_light(&raw);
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
                date: s.date,
                event_at: s.event_at,
                title: s.title,
                host: s.host,
                total_blocks: parsed.blocks.len(),
                user_blocks: users.len(),
                assistant_blocks: parsed.blocks.iter().filter(|b| b.role == "assistant").count(),
                raw_bytes: raw.len(),
                user_bytes: users.iter().map(|b| b.content.len()).sum(),
                user_preview,
            })
        })
        .collect::<Result<_>>()?;
    Ok(ListResult { sessions })
}

pub(crate) fn validate_role(role: &str) -> Result<()> {
    if !matches!(role, "all" | "user" | "assistant") {
        bail!("无效的 role: {role}");
    }
    Ok(())
}

pub(crate) fn session_path(entry: &SessionIndexEntry) -> String {
    entry.raw_rel_path.replace('\\', "/")
}

pub(crate) fn speaker_tag(role: &str) -> &'static str {
    match role {
        "user" => "[USER]",
        "assistant" => "[ASSISTANT]",
        _ => "[HOST NOTICE]",
    }
}

fn resolve_target<'a>(
    store: &ProjectStore,
    target: &str,
    snapshot: &'a OnceCell<Result<IndexMeta>>,
) -> Result<(String, Option<&'a SessionIndexEntry>)> {
    if !is_safe_relative_path(target) {
        bail!("无效的读取目标: {target}");
    }
    if target == "INDEX.md" {
        return Ok((target.to_string(), None));
    }
    let explicit = target.ends_with(".md") && target.starts_with("sessions/");
    if target.contains('/') && !explicit {
        bail!("无效的会话路径: {target}");
    }
    let meta = snapshot.get_or_init(|| store.load_index_meta()).as_ref()
        .map_err(|error| anyhow::anyhow!("{error:#}"))?;
    let sessions = &meta.sessions;
    let mut entry = sessions.iter().find(|s| {
        if explicit { session_path(s) == target } else { s.session_id == target }
    });
    // Readers often drop or mistype the `YYYY-MM/` directory (`sessions/<id>.md`, `<id>.md`).
    // When the literal target resolves to nothing, fall back to a unique file-stem match.
    let stem_fallback = entry.is_none()
        && target.ends_with(".md")
        && !(explicit && store.root.join(target).is_file());
    if stem_fallback {
        entry = unique_session_by_stem(sessions, target)?;
    }
    let path = if explicit && !stem_fallback {
        target.to_string()
    } else if let Some(s) = entry {
        session_path(s)
    } else {
        bail!("找不到会话: {target}");
    };
    Ok((path, entry))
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
    read_memory_with_snapshot(store, request, &OnceCell::new())
}

fn read_memory_with_snapshot(
    store: &ProjectStore,
    request: &ReadRequest,
    snapshot: &OnceCell<Result<IndexMeta>>,
) -> Result<ReadResult> {
    validate_role(&request.role)?;
    let (path, entry) = resolve_target(store, &request.target.replace('\\', "/"), snapshot)?;
    let raw = if path == "INDEX.md" && crate::segidx::has_pending_sessions(store) {
        let meta = snapshot
            .get_or_init(|| store.load_index_meta())
            .as_ref()
            .map_err(|error| anyhow::anyhow!("{error:#}"))?;
        render_index_markdown(&store.project_name, meta)
    } else {
        read_file(store, &path)?
    };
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
        let (parsed, spans) = parse_session_with_spans_light(&raw);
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
        let date = entry.map(|s| s.date.clone()).or_else(|| {
            crate::storage::parse_flexible_timestamp(&parsed.started_at)
                .map(|t| t.date_naive().to_string())
        });
        let title = entry.map_or(parsed.title, |s| s.title.clone());
        (title, date, rendered)
    };
    if request.around_block.is_some() && block_line.is_none() {
        bail!(
            "指定角色中找不到块: {}",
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
    let snapshot = OnceCell::new();
    requests
        .iter()
        .map(|request| match read_memory_with_snapshot(store, request, &snapshot) {
            Ok(result) => ReadBatchItem::Success(result),
            Err(error) => ReadBatchItem::Error {
                target: request.target.clone(),
                error: format!("{error:#}"),
            },
        })
        .collect()
}
