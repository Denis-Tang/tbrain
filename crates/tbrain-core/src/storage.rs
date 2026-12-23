use crate::config::atomic_write;
use crate::gitinfo::{display_path, Worktree};
use crate::origin::{is_host_notice, NOTICE};
use anyhow::{anyhow, Context, Result};
use chrono::{DateTime, NaiveDate, NaiveDateTime, Utc};
use fs2::FileExt;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::path::{Path, PathBuf};

/// How prominently a rule is shown: constraints in full at the top, principles by title,
/// decisions only through search. See docs/MEMORY_RULES.md.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RuleLevel {
    Constraint,
    #[default]
    Principle,
    Decision,
}

impl RuleLevel {
    pub fn label(self) -> &'static str {
        match self {
            Self::Constraint => "硬约束",
            Self::Principle => "原则",
            Self::Decision => "决定",
        }
    }
}

/// `text` is a navigation title only; the evidence is the whole user block at `source_ref`,
/// and `quote` merely locates the relevant words inside it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LongTermRule {
    pub id: String,
    pub text: String,
    pub source_ref: String,
    pub updated_at: String,
    #[serde(default)]
    pub quote: Option<String>,
    #[serde(default = "first_version")]
    pub version: u32,
    #[serde(default)]
    pub level: RuleLevel,
    /// Worktree top directory the rule is limited to; `None` applies to the whole project.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree: Option<String>,
    /// Time of the user message at `source_ref`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence_at: Option<String>,
}

fn first_version() -> u32 {
    1
}

impl Default for LongTermRule {
    fn default() -> Self {
        Self {
            id: String::new(),
            text: String::new(),
            source_ref: String::new(),
            updated_at: String::new(),
            quote: None,
            version: first_version(),
            level: RuleLevel::default(),
            worktree: None,
            evidence_at: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RetiredRule {
    pub id: String,
    pub text: String,
    pub source_ref: String,
    pub retired_at: String,
    #[serde(default)]
    pub superseded_by: Option<String>,
    #[serde(default)]
    pub reason: Option<String>,
    #[serde(default = "first_version")]
    pub version: u32,
}

impl Default for RetiredRule {
    fn default() -> Self {
        Self {
            id: String::new(),
            text: String::new(),
            source_ref: String::new(),
            retired_at: String::new(),
            superseded_by: None,
            reason: None,
            version: first_version(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionIndexEntry {
    pub session_id: String,
    pub date: String,
    pub title: String,
    pub raw_rel_path: String,
    pub host: String,
    #[serde(default)]
    pub event_at: Option<String>,
    #[serde(default)]
    pub recorded_at: Option<String>,
    #[serde(default)]
    pub entities: Vec<String>,
}

impl SessionIndexEntry {
    pub(crate) fn event_time(&self) -> Option<DateTime<Utc>> {
        self.event_at
            .as_deref()
            .and_then(parse_flexible_timestamp)
            .or_else(|| parse_flexible_timestamp(&self.date))
    }

    pub(crate) fn merge_entities(&mut self, incoming: impl IntoIterator<Item = String>) -> bool {
        let old_len = self.entities.len();
        let mut seen = HashSet::new();
        self.entities
            .retain(|entity| seen.insert(entity.to_lowercase()));
        self.entities.truncate(64);
        let mut changed = self.entities.len() != old_len;
        for entity in incoming {
            if self.entities.len() == 64 {
                break;
            }
            if !entity.is_empty() && seen.insert(entity.to_lowercase()) {
                self.entities.push(entity);
                changed = true;
            }
        }
        changed
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ActiveSessionRecord {
    pub project_id: String,
    pub host: String,
    pub host_session_id: String,
    pub session_id: String,
    pub session_rel_path: String,
    pub last_round: u32,
    pub last_user_block_id: Option<String>,
    pub last_user_timestamp: Option<String>,
    pub last_activity_at: String,
    #[serde(default)]
    pub transcript_cursor: usize,
    /// Rules this session was last shown; `None` until the first delivery.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seen_rules: Option<Vec<SeenRule>>,
    /// SessionStart already injected the startup note into this host session,
    /// so the first PreInvocation must not inject it a second time.
    #[serde(default)]
    pub startup_delivered: bool,
    /// Top directory of the Git worktree the session started in, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree: Option<String>,
}

/// One rule as a session last saw it, so later turns can report only what changed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SeenRule {
    pub id: String,
    pub version: u32,
    pub level: RuleLevel,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ActiveSessionsState {
    #[serde(default)]
    pub by_host_key: HashMap<String, ActiveSessionRecord>,
    #[serde(default)]
    pub latest_host_key: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MessageBlock {
    pub block_id: String,
    pub role: String, // "user" | "assistant" | "notice" (origin.rs)
    pub round: u32,
    pub timestamp: String,
    pub content: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParsedSession {
    pub session_id: String,
    pub host: String,
    pub host_session_id: String,
    pub started_at: String,
    /// Git worktree and branch the session started in; empty when unknown.
    #[serde(default)]
    pub worktree: String,
    #[serde(default)]
    pub branch: String,
    pub title: String,
    pub change_lines: Vec<String>,
    pub blocks: Vec<MessageBlock>,
    #[serde(skip)]
    original: Option<String>,
}

impl ParsedSession {
    pub(crate) fn index_entry(&self, raw_rel_path: String) -> SessionIndexEntry {
        let mut entry = SessionIndexEntry {
            session_id: self.session_id.clone(),
            date: parse_flexible_timestamp(&self.started_at)
                .map(|at| at.date_naive().to_string())
                .unwrap_or_default(),
            title: self.title.clone(),
            raw_rel_path,
            host: self.host.clone(),
            event_at: Some(self.started_at.clone()),
            recorded_at: None,
            entities: Vec::new(),
        };
        entry.merge_entities(self.blocks.iter().flat_map(|b| message_entities(&b.content)));
        entry
    }
}

pub struct ProjectStore {
    pub project_id: String,
    pub project_name: String,
    pub root: PathBuf,
}

impl ProjectStore {
    pub fn new(memory_root: &Path, project_id: &str, project_name: &str) -> Self {
        Self {
            project_id: project_id.to_string(),
            project_name: project_name.to_string(),
            root: memory_root.join(project_id),
        }
    }

    pub fn index_path(&self) -> PathBuf {
        self.root.join("INDEX.md")
    }

    pub fn active_state_path(&self) -> PathBuf {
        self.root.join("state").join("active_sessions.json")
    }

    pub fn index_meta_path(&self) -> PathBuf {
        self.root.join("state").join("index_meta.json")
    }

    pub fn lock(&self) -> Result<File> {
        fs::create_dir_all(&self.root)?;
        let lock_path = self.root.join(".tbrain.lock");
        let file = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .open(&lock_path)
            .with_context(|| format!("打开项目锁失败: {}", lock_path.display()))?;
        file.lock_exclusive()?;
        Ok(file)
    }

    pub fn ensure_initialized(&self) -> Result<()> {
        fs::create_dir_all(self.root.join("sessions"))?;
        fs::create_dir_all(self.root.join("state"))?;
        if !self.index_path().exists() {
            // Only INDEX.md lost: re-render it rather than resetting the rules behind it.
            let meta = self.load_index_meta()?;
            self.write_index_and_meta(&meta)?;
        }
        Ok(())
    }

    pub fn load_index_meta(&self) -> Result<IndexMeta> {
        let p = self.index_meta_path();
        if !p.exists() {
            return Ok(IndexMeta::default());
        }
        let raw = fs::read_to_string(&p)?;
        Ok(serde_json::from_str(&raw).unwrap_or_default())
    }

    pub fn write_index_and_meta(&self, meta: &IndexMeta) -> Result<()> {
        let mut meta = meta.clone();
        meta.sessions
            .sort_by_cached_key(|s| std::cmp::Reverse((s.event_time(), s.session_id.clone())));
        let meta_json = serde_json::to_string_pretty(&meta)?;
        atomic_write(&self.index_meta_path(), meta_json.as_bytes())?;
        let md = render_index_markdown(&self.project_name, &meta);
        atomic_write(&self.index_path(), md.as_bytes())?;
        Ok(())
    }

    pub fn load_active_state(&self) -> Result<ActiveSessionsState> {
        let p = self.active_state_path();
        if !p.exists() {
            return Ok(ActiveSessionsState::default());
        }
        let raw = fs::read_to_string(&p)?;
        Ok(serde_json::from_str(&raw).unwrap_or_default())
    }

    pub fn save_active_state(&self, state: &ActiveSessionsState) -> Result<()> {
        let json = serde_json::to_string_pretty(state)?;
        atomic_write(&self.active_state_path(), json.as_bytes())
    }

    /// Called under the project lock after rules were shown to `host_key`.
    pub fn record_seen_rules(&self, host_key: &str, seen: Vec<SeenRule>) -> Result<()> {
        let mut state = self.load_active_state()?;
        let rec = state
            .by_host_key
            .get_mut(host_key)
            .ok_or_else(|| anyhow!("找不到活动会话: {host_key}"))?;
        if rec.seen_rules.as_ref() == Some(&seen) {
            return Ok(());
        }
        rec.seen_rules = Some(seen);
        self.save_active_state(&state)
    }

    /// Called under the project lock after a SessionStart injection.
    pub fn mark_startup_delivered(&self, host_key: &str) -> Result<()> {
        let mut state = self.load_active_state()?;
        let rec = state
            .by_host_key
            .get_mut(host_key)
            .ok_or_else(|| anyhow!("找不到活动会话: {host_key}"))?;
        if rec.startup_delivered {
            return Ok(());
        }
        rec.startup_delivered = true;
        self.save_active_state(&state)
    }

    pub fn get_or_create_session(
        &self,
        host: &str,
        host_session_id: &str,
        now: DateTime<Utc>,
    ) -> Result<ActiveSessionRecord> {
        self.open_session(host, host_session_id, now, None)
    }

    /// Like `get_or_create_session`, recording the Git worktree when it creates the session.
    pub fn open_session(
        &self,
        host: &str,
        host_session_id: &str,
        now: DateTime<Utc>,
        origin: Option<&Worktree>,
    ) -> Result<ActiveSessionRecord> {
        self.ensure_initialized()?;
        let mut state = self.load_active_state()?;
        let host_key = format!("{}:{}", host.to_ascii_lowercase(), host_session_id);
        if let Some(rec) = state.by_host_key.get_mut(&host_key) {
            rec.last_activity_at = Utc::now().to_rfc3339();
            let cloned = rec.clone();
            state.latest_host_key = Some(host_key);
            self.save_active_state(&state)?;
            return Ok(cloned);
        }

        let month = now.format("%Y-%m").to_string();
        let short_id = &uuid::Uuid::new_v4().simple().to_string()[..6];
        let session_id = format!("{}_{}", now.format("%Y-%m-%d_%H%M%S"), short_id);
        let rel_path = format!("sessions/{}/{}.md", month, session_id);
        let abs_path = self.root.join(&rel_path);
        if let Some(parent) = abs_path.parent() {
            fs::create_dir_all(parent)?;
        }

        let parsed = ParsedSession {
            session_id: session_id.clone(),
            host: host.to_string(),
            host_session_id: host_session_id.to_string(),
            started_at: now.to_rfc3339(),
            worktree: origin.map(|w| display_path(&w.top)).unwrap_or_default(),
            branch: origin.and_then(|w| w.head.clone()).unwrap_or_default(),
            title: format!("{} 会话 ({})", host, now.format("%m-%d %H:%M")),
            change_lines: Vec::new(),
            blocks: Vec::new(),
            original: None,
        };
        atomic_write(&abs_path, render_session_markdown(&parsed).as_bytes())?;

        // Register in INDEX.md session list immediately so it is discoverable.
        let mut meta = self.load_index_meta()?;
        let mut entry = parsed.index_entry(rel_path.clone());
        entry.recorded_at = Some(Utc::now().to_rfc3339());
        meta.sessions.insert(0, entry);
        self.write_index_and_meta(&meta)?;

        let rec = ActiveSessionRecord {
            project_id: self.project_id.clone(),
            host: host.to_string(),
            host_session_id: host_session_id.to_string(),
            session_id,
            session_rel_path: rel_path,
            last_round: 0,
            last_user_block_id: None,
            last_user_timestamp: None,
            last_activity_at: Utc::now().to_rfc3339(),
            transcript_cursor: 0,
            seen_rules: None,
            startup_delivered: false,
            worktree: (!parsed.worktree.is_empty()).then(|| parsed.worktree.clone()),
        };
        state.by_host_key.insert(host_key.clone(), rec.clone());
        state.latest_host_key = Some(host_key);
        self.save_active_state(&state)?;
        Ok(rec)
    }

    pub fn append_message(
        &self,
        host: &str,
        host_session_id: &str,
        role: &str,
        content: &str,
        timestamp: DateTime<Utc>,
    ) -> Result<Option<MessageBlock>> {
        self.append_message_from(host, host_session_id, role, content, timestamp, None)
    }

    /// Like `append_message`; a session it creates records `origin` as its worktree.
    pub fn append_message_from(
        &self,
        host: &str,
        host_session_id: &str,
        role: &str,
        content: &str,
        timestamp: DateTime<Utc>,
        origin: Option<&Worktree>,
    ) -> Result<Option<MessageBlock>> {
        let trimmed = content.trim();
        if trimmed.is_empty() {
            return Ok(None);
        }
        let mut rec = self.open_session(host, host_session_id, timestamp, origin)?;
        let abs_path = self.root.join(&rec.session_rel_path);
        let mut raw = fs::read_to_string(&abs_path)?;
        let parsed = parse_session_markdown(&raw)?;

        // Idempotent dedup: skip if exact same role + content was just recorded.
        if let Some(last) = parsed.blocks.last() {
            if last.role == role && last.content.trim() == trimmed {
                return Ok(None);
            }
        }

        let (round, block_id) = if role == "user" {
            let next_round = rec.last_round + 1;
            (next_round, format!("U{}", next_round))
        } else {
            let cur_round = rec.last_round.max(1);
            let existing_a = parsed
                .blocks
                .iter()
                .filter(|b| b.role == "assistant" && b.round == cur_round)
                .count();
            let id = if existing_a == 0 {
                format!("A{}", cur_round)
            } else {
                format!("A{}-{}", cur_round, existing_a + 1)
            };
            (cur_round, id)
        };

        let block = MessageBlock {
            block_id: block_id.clone(),
            role: role.to_string(),
            round,
            timestamp: timestamp.to_rfc3339(),
            content: content.to_string(),
        };
        let new_title = (role == "user"
            && !parsed.blocks.iter().any(|b| b.role == "user")
            && is_default_session_title(&parsed.title))
        .then(|| derive_auto_title(content, 48))
        .filter(|title| !title.is_empty());
        if let Some(title) = &new_title {
            if let Some(end) = raw.find('\n') {
                let end = end - usize::from(raw[..end].ends_with('\r'));
                raw.replace_range(..end, &format!("# {title}"));
            }
        }
        if !raw.ends_with("\n\n") && !raw.ends_with("\r\n\r\n") {
            if !raw.ends_with('\n') {
                raw.push('\n');
            }
            raw.push('\n');
        }
        write_message_block(&mut raw, &block);
        atomic_write(&abs_path, raw.as_bytes())?;
        let mut meta = self.load_index_meta()?;
        if let Some(entry) = meta
            .sessions
            .iter_mut()
            .find(|s| s.session_id == rec.session_id)
        {
            let mut index_changed = entry.merge_entities(message_entities(content));
            if let Some(title) = new_title {
                if is_default_session_title(&entry.title) {
                    entry.title = title;
                    index_changed = true;
                }
            }
            if index_changed {
                self.write_index_and_meta(&meta)?;
            }
        }

        // Update active state
        let mut state = self.load_active_state()?;
        let host_key = format!("{}:{}", host.to_ascii_lowercase(), host_session_id);
        if role == "user" {
            rec.last_round = round;
            rec.last_user_block_id = Some(block_id);
            rec.last_user_timestamp = Some(timestamp.to_rfc3339());
        }
        rec.last_activity_at = Utc::now().to_rfc3339();
        state.by_host_key.insert(host_key.clone(), rec);
        state.latest_host_key = Some(host_key);
        self.save_active_state(&state)?;

        Ok(Some(block))
    }

    pub(crate) fn append_session_records(&self, session_rel_path: &str, lines: &str) -> Result<()> {
        let abs_path = self.resolve_memory_file(&session_rel_path.replace('\\', "/"))?;
        let mut raw = fs::read_to_string(&abs_path)?;
        let transcript = transcript_layout(&raw).0.ok_or_else(|| anyhow!("会话缺少原话区"))?;
        let changes = raw[..transcript].rfind("\n## 变更区").ok_or_else(|| anyhow!("会话缺少变更区"))?;
        let section = &raw[changes + "\n## 变更区".len()..transcript];
        let newline = if raw[..transcript].ends_with("\r\n") { "\r\n" } else { "\n" };
        let records = lines.replace('\n', newline);
        if section.trim() == "（无）" {
            let start = transcript - section.trim_start().len();
            raw.replace_range(start..start + "（无）".len(), &records);
        } else {
            raw.insert_str(transcript, &format!("{records}{newline}{newline}"));
        }
        atomic_write(&abs_path, raw.as_bytes())?;
        Ok(())
    }

    /// The user message a rule cites as `sessions/….md#U3`.
    pub fn cited_user_block(&self, source_ref: &str) -> Result<MessageBlock> {
        let (path, id) = parse_source_ref(source_ref).ok_or_else(|| anyhow!("无效的会话来源: {source_ref}"))?;
        let session = read_and_parse_session(&self.resolve_memory_file(&path)?)?;
        let block = session.blocks.into_iter().find(|b| b.block_id == id)
            .ok_or_else(|| anyhow!("来源块不存在: {source_ref}"))?;
        if block.role != "user" {
            return Err(anyhow!("来源必须是用户块: {source_ref}"));
        }
        Ok(block)
    }

    pub(crate) fn resolve_memory_file(&self, relative: &str) -> Result<PathBuf> {
        if !is_safe_relative_path(relative) {
            return Err(anyhow!("无效的记忆路径: {relative}"));
        }
        let root = self.root.canonicalize()?;
        let base = match relative.split_once('/') {
            Some(("sessions", _)) => root.join("sessions"),
            None if relative == "INDEX.md" => root,
            _ => return Err(anyhow!("无效的记忆路径: {relative}")),
        };
        let path = self
            .root
            .join(relative)
            .canonicalize()
            .with_context(|| format!("记忆文件不存在: {relative}"))?;
        if !path.starts_with(base) || !path.is_file() {
            return Err(anyhow!("无效的记忆文件: {relative}"));
        }
        Ok(path)
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct IndexMeta {
    #[serde(default)]
    pub rules: Vec<LongTermRule>,
    #[serde(default)]
    pub sessions: Vec<SessionIndexEntry>,
    #[serde(default)]
    pub retired_rules: Vec<RetiredRule>,
}

pub fn render_index_markdown(project_name: &str, meta: &IndexMeta) -> String {
    let mut out = String::new();
    out.push_str(&format!("# {} · 项目记忆总目录\n\n", project_name));
    out.push_str("## 长期规则\n\n");
    if meta.rules.is_empty() {
        out.push_str("（暂无沉淀的长期规则）\n\n");
    } else {
        for r in &meta.rules {
            let scope = r.worktree.as_deref().map_or("全项目".to_string(), |w| format!("仅工作树 {w}"));
            out.push_str(&format!(
                "- **{} v{}** [{} · {scope}] {} `[来源: {} | 更新: {}]`\n",
                r.id, r.version, r.level.label(), r.text, r.source_ref, r.updated_at
            ));
        }
        out.push('\n');
    }

    out.push_str("## 会话目录\n\n");
    if meta.sessions.is_empty() {
        out.push_str("（暂无会话记录）\n");
    } else {
        for s in &meta.sessions {
            out.push_str(&format!("- {} | [{}] {} | [原话]({})\n", s.date, s.host, s.title, s.raw_rel_path));
        }
    }
    if !meta.retired_rules.is_empty() {
        out.push_str("\n## 已退役旧规则\n\n");
        for rule in &meta.retired_rules {
            out.push_str(&format!(
                "- **{}** {} `[来源: {} | 退役: {}]`",
                rule.id, rule.text, rule.source_ref, rule.retired_at
            ));
            if let Some(id) = &rule.superseded_by {
                out.push_str(&format!(" | 替代: {id}"));
            }
            if let Some(reason) = &rule.reason {
                out.push_str(&format!(" | 原因: {reason}"));
            }
            out.push('\n');
        }
    }
    out
}

fn write_message_block(out: &mut String, block: &MessageBlock) {
    out.push_str(&format!("### {} [{}]\n", block.block_id, block.timestamp));
    // A body line that reads as a message header gets one more backslash, so only real headers
    // match. Older versions and hand-edited files need nothing else to find the boundaries.
    for line in block.content.split_inclusive('\n') {
        if is_header_text(line) {
            out.push('\\');
        }
        out.push_str(line);
    }
    out.push_str("\n\n");
}

fn unescape_body(body: &str) -> String {
    body.split_inclusive('\n')
        .map(|line| match line.strip_prefix('\\') {
            Some(rest) if is_header_text(rest) => rest,
            _ => line,
        })
        .collect()
}

/// A message header, possibly already escaped any number of times.
fn is_header_text(line: &str) -> bool {
    line.trim_end_matches(['\r', '\n'])
        .trim_start_matches('\\')
        .strip_prefix("### ")
        .and_then(parse_block_header)
        .is_some()
}

pub fn render_session_markdown(session: &ParsedSession) -> String {
    if let Some(raw) = &session.original {
        if parse_session(raw) == *session {
            return raw.clone();
        }
    }
    let mut out = String::new();
    out.push_str(&format!("# {}\n\n", session.title));
    out.push_str(&format!(
        "- session_id: `{}`\n- host: `{}`\n- host_session_id: `{}`\n- started_at: `{}`\n\n",
        session.session_id, session.host, session.host_session_id, session.started_at
    ));
    if !session.worktree.is_empty() {
        out.insert_str(
            out.len() - 1,
            &format!("- worktree: `{}`
- branch: `{}`
", session.worktree, session.branch),
        );
    }
    out.push_str("## 变更区\n\n");
    if session.change_lines.is_empty() {
        out.push_str("（无）\n\n");
    } else {
        for line in &session.change_lines {
            out.push_str(line);
            out.push('\n');
        }
        out.push('\n');
    }
    out.push_str("## 会话原话\n\n");
    for block in &session.blocks {
        write_message_block(&mut out, block);
    }
    out
}

pub fn read_and_parse_session(path: &Path) -> Result<ParsedSession> {
    let raw = fs::read_to_string(path)
        .with_context(|| format!("读取会话文档失败: {}", path.display()))?;
    parse_session_markdown(&raw)
}

pub fn parse_session_markdown(raw: &str) -> Result<ParsedSession> {
    Ok(parse_session(raw))
}

fn parse_session(raw: &str) -> ParsedSession {
    let mut title = String::new();
    let mut session_id = String::new();
    let mut host = String::new();
    let mut host_session_id = String::new();
    let mut started_at = String::new();
    let mut worktree = String::new();
    let mut branch = String::new();
    let mut change_lines = Vec::new();
    let (transcript, layout) = transcript_layout(raw);
    let mut changes = false;
    for line in raw[..transcript.unwrap_or(raw.len())].lines() {
        if line.trim() == "## 变更区" {
            changes = true;
            continue;
        }
        if changes {
            if line.trim().starts_with("- ") {
                change_lines.push(line.trim().to_string());
            }
        } else if line.starts_with("# ") && title.is_empty() {
            title = line[2..].trim().to_string();
        } else if let Some(val) = extract_meta(line, "session_id") {
            session_id = val;
        } else if let Some(val) = extract_meta(line, "host") {
            host = val;
        } else if let Some(val) = extract_meta(line, "host_session_id") {
            host_session_id = val;
        } else if let Some(val) = extract_meta(line, "started_at") {
            started_at = val;
        } else if let Some(val) = extract_meta(line, "worktree") {
            worktree = val;
        } else if let Some(val) = extract_meta(line, "branch") {
            branch = val;
        }
    }

    let blocks = layout
        .into_iter()
        .map(|span| {
            let body = &raw[span.body..span.end];
            // Writers add two line endings after each block. Preserve all body whitespace.
            let content = body
                .strip_suffix("\n\n")
                .or_else(|| body.strip_suffix("\r\n\r\n"))
                .unwrap_or(body);
            let content = unescape_body(content);
            // Versions up to 2.7.1 stored host notices as user messages. The file keeps
            // them; they are told apart on every read.
            let role = if !span.id.starts_with('U') {
                "assistant"
            } else if is_host_notice(&host, &content) {
                NOTICE
            } else {
                "user"
            };
            MessageBlock {
                round: parse_round_from_block_id(&span.id),
                block_id: span.id,
                timestamp: span.timestamp,
                role: role.to_string(),
                content,
            }
        })
        .collect();

    ParsedSession {
        session_id,
        host,
        host_session_id,
        started_at,
        worktree,
        branch,
        title,
        change_lines,
        blocks,
        original: Some(raw.to_string()),
    }
}

pub(crate) struct BlockSpan {
    pub id: String,
    pub timestamp: String,
    pub header: usize,
    pub body: usize,
    pub end: usize,
    pub line: usize,
}

pub(crate) fn transcript_layout(raw: &str) -> (Option<usize>, Vec<BlockSpan>) {
    let mut transcript = None;
    let mut blocks: Vec<BlockSpan> = Vec::new();
    let mut offset = 0;
    for (index, chunk) in raw.split_inclusive('\n').enumerate() {
        let start = offset;
        offset += chunk.len();
        let line = chunk.trim_end_matches(['\r', '\n']);
        if transcript.is_none() {
            if line.trim() == "## 会话原话" {
                transcript = Some(start);
            }
        } else if let Some((id, timestamp)) = line.strip_prefix("### ").and_then(parse_block_header)
        {
            if let Some(previous) = blocks.last_mut() {
                previous.end = previous.end.min(start);
            }
            blocks.push(BlockSpan {
                id,
                timestamp,
                header: start,
                body: offset,
                end: raw.len(),
                line: index + 1,
            });
        }
    }
    (transcript, blocks)
}

fn extract_meta(line: &str, key: &str) -> Option<String> {
    let prefix = format!("- {}: ", key);
    let rest = line.trim().strip_prefix(&prefix)?;
    Some(rest.trim().trim_matches('`').to_string())
}

fn parse_block_header(rest: &str) -> Option<(String, String)> {
    let (id, tail) = rest.split_once(char::is_whitespace)?;
    let timestamp = tail
        .trim_start()
        .strip_prefix('[')?
        .trim_end()
        .strip_suffix(']')?;
    let bytes = timestamp.as_bytes();
    (is_block_id(id)
        && bytes.len() >= 10
        && bytes[..4].iter().all(u8::is_ascii_digit)
        && bytes[4] == b'-'
        && !timestamp.contains([']', '\r', '\n'])
        && parse_flexible_timestamp(timestamp).is_some())
    .then(|| (id.to_string(), timestamp.to_string()))
}

fn is_block_id(id: &str) -> bool {
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    if let Some(user) = id.strip_prefix('U') {
        digits(user)
    } else if let Some(assistant) = id.strip_prefix('A') {
        assistant
            .split_once('-')
            .map_or_else(|| digits(assistant), |(a, b)| digits(a) && digits(b))
    } else {
        false
    }
}

/// Splits `sessions/….md#U3` into path and block id. Versions before 2.7 could also cite a
/// proposal together with the user's confirmation (`#A2+U3`); the confirmation is the evidence.
pub fn parse_source_ref(source_ref: &str) -> Option<(String, String)> {
    let normalized = source_ref.trim().replace('\\', "/");
    let (path, fragment) = normalized.split_once('#')?;
    let id = fragment.rsplit('+').next()?;
    (path.starts_with("sessions/") && path.ends_with(".md") && is_safe_relative_path(path)
        && fragment.split('+').all(is_block_id))
        .then(|| (path.to_string(), id.to_string()))
}

pub(crate) fn collapse_whitespace(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn message_entities(content: &str) -> Vec<String> {
    let scan = if content.len() > 16_000 && content.chars().nth(16_000).is_some() {
        let end = content
            .char_indices()
            .nth(8_000)
            .map_or(content.len(), |(i, _)| i);
        &content[..end]
    } else {
        content
    };
    extract_engineering_entities(scan)
}

pub fn extract_engineering_entities(text: &str) -> Vec<String> {
    let mut seen = HashSet::new();
    engineering_entity_occurrences(text)
        .filter_map(|(_, entity)| seen.insert(entity.to_lowercase()).then_some(entity))
        .take(24)
        .collect()
}

/// Uncapped occurrences for finding the original evidence in historical blocks.
pub(crate) fn engineering_entity_occurrences(
    text: &str,
) -> impl Iterator<Item = (usize, String)> + '_ {
    let word_char =
        |c: char| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | '/' | '\\' | '~');
    let mut chars = text.char_indices().peekable();
    let mut words = std::iter::from_fn(move || {
        let (start, first) = chars.find(|&(_, c)| word_char(c))?;
        let mut end = start + first.len_utf8();
        let tail = text[start..].as_bytes();
        let explicit_path = text[start..].starts_with(['/', '\\'])
            || text[start..].starts_with("./")
            || text[start..].starts_with("../")
            || text[start..].starts_with("~/")
            || (first.is_ascii_alphabetic()
                && tail.get(1) == Some(&b':')
                && tail.get(2).is_some_and(|&b| matches!(b, b'/' | b'\\')));
        if explicit_path {
            let quote = text[..start]
                .chars()
                .next_back()
                .filter(|&c| matches!(c, '"' | '\'' | '`'));
            if let Some(path) = quote
                .and_then(|q| text[start..].split_once(q).map(|(path, _)| path))
                .filter(|path| !path.contains(['\r', '\n']) && engineering_file(path))
            {
                let end = start + path.len();
                while chars.peek().is_some_and(|&(i, _)| i < end) {
                    chars.next();
                }
                return Some((start, end, path));
            }
        }
        while let Some(&(i, c)) = chars.peek() {
            let prefix = &text[start..i];
            let colon = c == ':'
                && ((explicit_path && prefix.len() == 1 && first.is_ascii_alphabetic())
                    || ((prefix.eq_ignore_ascii_case("http")
                        || prefix.eq_ignore_ascii_case("https"))
                        && text[i..].starts_with("://")));
            let path_letter =
                explicit_path && !c.is_ascii() && c.is_alphanumeric() && !engineering_file(prefix);
            if !word_char(c) && !colon && !path_letter {
                break;
            }
            end = i + c.len_utf8();
            chars.next();
        }
        Some((start, end, text[start..end].trim_end_matches('.')))
    })
    .peekable();

    std::iter::from_fn(move || {
        while let Some((start, end, word)) = words.next() {
            let lower = word.to_ascii_lowercase();
            let next = words.peek().copied().filter(|&(next_start, _, _)| {
                text[end..next_start]
                    .chars()
                    .all(|c| c.is_whitespace() || c == ':')
                    && !text[end..next_start].contains('\n')
            });
            let candidate = if let Some((_, _, cmd)) = next.filter(|&(_, _, cmd)| {
                matches!(
                    lower.as_str(),
                    "tbrain" | "cargo" | "git" | "npm" | "pytest"
                ) && cmd.len() <= 64
                    && cmd.starts_with(|c: char| c.is_ascii_alphabetic())
                    && cmd
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
            }) {
                Some((start, format!("{word} {cmd}")))
            } else if let Some((pos, _, code)) = next.filter(|&(_, _, code)| {
                matches!(lower.as_str(), "http" | "error" | "code")
                    && code.len() == 3
                    && code.bytes().all(|b| b.is_ascii_digit())
            }) {
                Some(if lower == "http" {
                    (start, format!("{word} {code}"))
                } else {
                    (pos, code.to_string())
                })
            } else if let Some((_, url)) = word.split_once("://") {
                let host = url.split('/').next().unwrap_or("");
                engineering_hostname(host)
                    .then(|| (start + word.len() - url.len(), host.to_string()))
            } else if engineering_file(word) {
                Some((start, word.replace('\\', "/")))
            } else if engineering_hostname(word) || engineering_number(word) {
                Some((start, word.to_string()))
            } else {
                let id = word.trim_start_matches('-');
                engineering_identifier(id).then(|| (start + word.len() - id.len(), id.to_string()))
            };
            if let Some((pos, entity)) =
                candidate.filter(|(_, entity)| !generic_engineering_entity(entity))
            {
                return Some((pos, entity));
            }
        }
        None
    })
}

fn engineering_file(word: &str) -> bool {
    word.rsplit_once('.').is_some_and(|(name, ext)| {
        !name.is_empty()
            && ext.len() <= 4
            && matches!(
                ext.to_ascii_lowercase().as_str(),
                "rs" | "py"
                    | "ts"
                    | "tsx"
                    | "js"
                    | "mjs"
                    | "jsx"
                    | "json"
                    | "toml"
                    | "yml"
                    | "yaml"
                    | "md"
                    | "sql"
                    | "css"
                    | "html"
                    | "exe"
                    | "ps1"
                    | "sh"
                    | "cmd"
            )
    })
}

fn engineering_hostname(word: &str) -> bool {
    word.rsplit_once('.').is_some_and(|(_, tld)| {
        (2..=24).contains(&tld.len())
            && tld.bytes().all(|b| b.is_ascii_alphabetic())
            && word.split('.').all(|label| {
                !label.is_empty()
                    && !label.starts_with('-')
                    && !label.ends_with('-')
                    && label
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'-')
            })
    })
}

fn engineering_number(word: &str) -> bool {
    let digits = word.bytes().take_while(u8::is_ascii_digit).count();
    if digits == 0 {
        return false;
    }
    let unit = &word[digits..];
    if unit.is_empty() {
        return (4..=5).contains(&digits)
            && word
                .parse::<u16>()
                .is_ok_and(|n| n >= 1000 && !(1900..=2099).contains(&n));
    }
    let unit = if let Some(fraction) = unit.strip_prefix('.') {
        let digits = fraction.bytes().take_while(u8::is_ascii_digit).count();
        if digits == 0 {
            return false;
        }
        &fraction[digits..]
    } else {
        unit
    };
    matches!(
        unit.to_ascii_lowercase().as_str(),
        "k" | "m"
            | "g"
            | "ns"
            | "us"
            | "ms"
            | "s"
            | "min"
            | "h"
            | "d"
            | "b"
            | "kb"
            | "mb"
            | "gb"
            | "tb"
            | "kib"
            | "mib"
            | "gib"
            | "hz"
            | "khz"
            | "mhz"
            | "ghz"
            | "px"
            | "fps"
    )
}

fn engineering_identifier(word: &str) -> bool {
    let bytes = word.as_bytes();
    if !(4..=64).contains(&bytes.len()) || !bytes.iter().any(u8::is_ascii_alphabetic) {
        return false;
    }
    if bytes[0].eq_ignore_ascii_case(&b'E')
        && (4..=7).contains(&bytes.len())
        && bytes[1..].iter().all(u8::is_ascii_digit)
    {
        return true;
    }
    if word.contains(['_', '-']) {
        return word
            .split(['_', '-'])
            .filter(|part| !part.is_empty())
            .count()
            >= 2
            && bytes
                .iter()
                .all(|&b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'));
    }
    bytes.iter().all(u8::is_ascii_alphanumeric)
        && (bytes.windows(2).any(|w| {
            (w[0].is_ascii_lowercase() || w[0].is_ascii_digit()) && w[1].is_ascii_uppercase()
        }) || bytes.windows(3).any(|w| {
            w[0].is_ascii_uppercase() && w[1].is_ascii_uppercase() && w[2].is_ascii_lowercase()
        }))
}

fn generic_engineering_entity(entity: &str) -> bool {
    matches!(
        entity.to_ascii_lowercase().as_str(),
        "true"
            | "false"
            | "null"
            | "none"
            | "json"
            | "utf-8"
            | "localhost"
            | "http"
            | "https"
            | "main.rs"
            | "lib.rs"
            | "readme.md"
            | "skill.md"
            | "cargo.toml"
            | "package.json"
            | "config.json"
            | "settings.json"
            | "hooks.json"
            | "index.html"
            | "app.js"
            | "style.css"
            | "git status"
            | "git diff"
            | "git log"
            | "cargo test"
            | "cargo build"
    )
}

pub(crate) fn is_safe_relative_path(path: &str) -> bool {
    !path.contains([':', '\\', '\0'])
        && path.split('/').all(|part| {
            !part.is_empty() && part != "." && part != ".." && !part.ends_with(['.', ' '])
        })
}

pub fn parse_flexible_timestamp(raw: &str) -> Option<DateTime<Utc>> {
    let raw = raw.trim();
    if let Ok(timestamp) = DateTime::parse_from_rfc3339(raw) {
        return Some(timestamp.with_timezone(&Utc));
    }
    let (date, rest) = raw.split_once(' ').unwrap_or((raw, ""));
    let date_format = if date.contains('/') {
        "%Y/%m/%d"
    } else {
        "%Y-%m-%d"
    };
    let date = NaiveDate::parse_from_str(date, date_format).ok()?;
    let mut time = rest.trim();
    if let Some(day) = time.strip_prefix('(') {
        let (day, tail) = day.split_once(')')?;
        if date_format != "%Y/%m/%d"
            || !["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"].contains(&day)
            || !tail.starts_with(' ')
        {
            return None;
        }
        time = tail.trim();
        if time.is_empty() {
            return None;
        }
    }
    if time.is_empty() {
        return Some(date.and_hms_opt(0, 0, 0)?.and_utc());
    }
    let time = ["%H:%M:%S", "%H:%M"]
        .iter()
        .find_map(|format| chrono::NaiveTime::parse_from_str(time, format).ok())?;
    Some(NaiveDateTime::new(date, time).and_utc())
}

pub fn is_default_session_title(title: &str) -> bool {
    let title = title.trim();
    title.is_empty()
        || title.rsplit_once(" 会话 (").is_some_and(|(host, date)| {
            !host.is_empty()
                && date.strip_suffix(')').is_some_and(|t| {
                    NaiveDateTime::parse_from_str(&format!("2000-{t}"), "%Y-%m-%d %H:%M").is_ok()
                })
        })
}

pub fn derive_auto_title(first_user_msg: &str, max_chars: usize) -> String {
    let compact = first_user_msg
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let Some((end, _)) = compact.char_indices().nth(max_chars) else {
        return compact;
    };
    let prefix = &compact[..end];
    let boundary = prefix
        .char_indices()
        .skip(max_chars * 2 / 3)
        .filter_map(|(i, c)| {
            if c.is_whitespace() {
                Some(i)
            } else if matches!(
                c,
                ',' | '.' | ':' | ';' | '!' | '?' | '，' | '。' | '：' | '；' | '！' | '？' | '、'
            ) {
                Some(i + c.len_utf8())
            } else {
                None
            }
        })
        .last()
        .unwrap_or(end);
    prefix[..boundary].trim_end().to_string()
}

fn parse_round_from_block_id(bid: &str) -> u32 {
    let digits: String = bid
        .chars()
        .skip(1)
        .take_while(|c| c.is_ascii_digit())
        .collect();
    digits.parse().unwrap_or(1)
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    #[test]
    fn extracts_engineering_entities_in_first_seen_order() {
        let text = r#"检查 D:\工作区\src\QueueStore.RS、D:/工作区/src/queuestore.rs、
            src\retry_policy.toml、wire_queue WireQueue retry-window ERR_QUEUE_FULL E0609。
            HTTP 429, error:502, code 418; tbrain read, cargo check, GIT switch, npm ci, pytest collect.
            https://api.example.com/v2 mirror.example.net 8080 5432 16k 220ms 24h 1.5s.
            WIRE_QUEUE true false NULL None JSON utf-8 localhost http https
            main.rs lib.rs README.md Cargo.toml package.json config.json settings.json hooks.json
            index.html app.js style.css git status git diff git log cargo test cargo build.
            ordinary words 502 2026 2026-12-07."#;
        assert_eq!(
            extract_engineering_entities(text),
            [
                "D:/工作区/src/QueueStore.RS",
                "src/retry_policy.toml",
                "wire_queue",
                "WireQueue",
                "retry-window",
                "ERR_QUEUE_FULL",
                "E0609",
                "HTTP 429",
                "502",
                "418",
                "tbrain read",
                "cargo check",
                "GIT switch",
                "npm ci",
                "pytest collect",
                "api.example.com",
                "mirror.example.net",
                "8080",
                "5432",
                "16k",
                "220ms",
                "24h",
                "1.5s",
            ],
        );
        let many = (0..30)
            .map(|i| format!("probe_item_{i}"))
            .collect::<Vec<_>>()
            .join(" ");
        let entities = extract_engineering_entities(&many);
        assert_eq!(entities.len(), 24);
        assert_eq!(entities.last().map(String::as_str), Some("probe_item_23"));
    }

    #[test]
    fn append_indexes_both_roles_keeps_known_entities_and_limits_them() {
        let tmp = tempfile::tempdir().unwrap();
        let store = ProjectStore::new(tmp.path(), "demo", "Demo");
        let at = Utc.with_ymd_and_hms(2026, 12, 6, 10, 0, 0).unwrap();
        store
            .append_message("codex", "append", "user", "Use QueueStore", at)
            .unwrap();
        let mut meta = store.load_index_meta().unwrap();
        meta.sessions[0].entities.push("Known Entity".into());
        store.write_index_and_meta(&meta).unwrap();
        let large = format!(
            "queueStore assistant_probe {} omitted_probe",
            "测".repeat(16_000)
        );
        store
            .append_message("codex", "append", "assistant", &large, at)
            .unwrap();
        let entry = store.load_index_meta().unwrap().sessions.remove(0);
        assert_eq!(
            entry.entities,
            ["QueueStore", "Known Entity", "assistant_probe"]
        );
        let raw = read_and_parse_session(&store.root.join(&entry.raw_rel_path)).unwrap();
        assert_eq!(raw.blocks[1].content, large);
        for batch in 0..4 {
            let text = (0..24)
                .map(|i| format!("probe_item_{batch}_{i}"))
                .collect::<Vec<_>>()
                .join(" ");
            store
                .append_message("codex", "append", "assistant", &text, at)
                .unwrap();
        }
        let entities = store.load_index_meta().unwrap().sessions.remove(0).entities;
        assert_eq!(entities.len(), 64);
        assert_eq!(
            &entities[..3],
            &["QueueStore", "Known Entity", "assistant_probe"]
        );
        assert_eq!(entities.last().map(String::as_str), Some("probe_item_2_12"));
    }

    #[test]
    fn legacy_active_state_with_pushed_blocks_still_loads() {
        let tmp = tempfile::tempdir().unwrap();
        let store = ProjectStore::new(tmp.path(), "demo", "Demo");
        let rec = store.get_or_create_session("pi", "legacy", Utc::now()).unwrap();
        let mut legacy = serde_json::to_value(rec).unwrap();
        legacy["pushed_blocks"] = serde_json::json!(["prior#U3"]);
        let rec: ActiveSessionRecord = serde_json::from_value(legacy).unwrap();
        assert_eq!(rec.seen_rules, None);
    }

    #[test]
    fn source_refs_name_one_block_even_in_the_old_two_block_form() {
        let at = |id: &str| Some(("sessions/a.md".to_string(), id.to_string()));
        assert_eq!(parse_source_ref("sessions/a.md#U6"), at("U6"));
        assert_eq!(parse_source_ref("sessions\\a.md#A5+U6"), at("U6"));
        for bad in ["sessions/a.md", "sessions/a.md#", "sessions/a.md#U6+", "a.md#U6", "sessions/../a.md#U6", "sessions/a.md#x"] {
            assert_eq!(parse_source_ref(bad), None, "{bad}");
        }
    }

}
