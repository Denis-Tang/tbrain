use crate::config::atomic_write;
use crate::gitinfo::{display_path, Worktree};
use anyhow::{anyhow, Context, Result};
use chrono::{DateTime, NaiveDate, NaiveDateTime, Utc};
use fs2::FileExt;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChangeKind {
    Conflict,
    NewRule,
    Revoke,
}

impl ChangeKind {
    pub fn label(&self) -> &'static str {
        match self {
            ChangeKind::Conflict => "CONFLICT",
            ChangeKind::NewRule => "NEW_RULE",
            ChangeKind::Revoke => "REVOKE",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingChange {
    pub id: String,
    pub kind: ChangeKind,
    pub session_id: String,
    pub session_rel_path: String,
    pub block_id: String,
    pub round: u32,
    pub user_timestamp: String,
    #[serde(default)]
    pub target_rule: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supersedes: Option<String>,
    #[serde(default)]
    pub note: Option<String>,
    pub created_at: String,
}

// Keep ordinary text readable. Quote only values that would break the line or
// look like another field, without interpreting escapes in legacy notes.
fn change_field(label: &str, value: &str) -> String {
    if value.trim() != value || value.is_empty() || value.contains(['\n', '\r', '|']) {
        let escaped = serde_json::Value::String(value.into()).to_string().replace('|', "\\u007c");
        format!(" | {label}(JSON): {escaped}")
    } else {
        format!(" | {label}: {value}")
    }
}

pub fn parse_change_line(line: &str, session_id: &str, session_rel_path: &str) -> Result<PendingChange> {
    let invalid = || anyhow!("变更行格式错误");
    let (header, body) = line.strip_prefix("- [PENDING | ")
        .and_then(|s| s.split_once("] 第 ")).ok_or_else(invalid)?;
    let (kind, rest) = header.split_once(" | ").ok_or_else(invalid)?;
    let kind = match kind {
        "NEW_RULE" => ChangeKind::NewRule,
        "CONFLICT" => ChangeKind::Conflict,
        "REVOKE" => ChangeKind::Revoke,
        _ => return Err(invalid()),
    };
    let (time, id) = rest.split_once(" | id:").ok_or_else(invalid)?;
    let (round, body) = body.split_once(" 轮 (").ok_or_else(invalid)?;
    let (block, mut fields) = body.split_once(')').ok_or_else(invalid)?;
    if id.is_empty() || time.is_empty() || !is_block_id(block) {
        return Err(invalid());
    }
    let mut change = PendingChange {
        id: id.into(), kind, session_id: session_id.into(), session_rel_path: session_rel_path.into(),
        block_id: block.into(), round: round.parse()?, user_timestamp: time.into(),
        target_rule: None, note: None, supersedes: None, created_at: time.into(),
    };
    if let Some((rest, previous)) = fields.rsplit_once(" | 取代: ") {
        if previous.starts_with("chg_") && !previous.contains(char::is_whitespace) {
            change.supersedes = Some(previous.into());
            fields = rest;
        }
    }
    if let Some((rest, created)) = fields.rsplit_once(" | 打标时间: ") {
        if DateTime::parse_from_rfc3339(created).is_ok() {
            change.created_at = created.into();
            fields = rest;
        }
    }
    let (target, note) = fields.split_once(" | 备注").map_or((fields, None), |(t, n)| (t, Some(n)));
    let decode = |field: &str| -> Result<String> {
        if let Some(json) = field.strip_prefix("(JSON): ") {
            Ok(serde_json::from_str(json)?)
        } else {
            Ok(field.strip_prefix(": ").ok_or_else(invalid)?.into())
        }
    };
    if !target.is_empty() {
        change.target_rule = Some(decode(target.strip_prefix(" | 目标").ok_or_else(invalid)?)?);
    }
    change.note = note.map(decode).transpose()?;
    Ok(change)
}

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
    #[serde(default = "default_source_basis")]
    pub basis: String,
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
            basis: default_source_basis(),
            quote: None,
            version: first_version(),
            level: RuleLevel::default(),
            worktree: None,
            evidence_at: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CandidateRule {
    pub id: String,
    pub text: String,
    pub source_ref: String,
    #[serde(default = "default_source_basis")]
    pub basis: String,
    #[serde(default)]
    pub quote: Option<String>,
    pub reason: String,
    #[serde(default)]
    pub supersedes_rule_id: Option<String>,
    pub created_at: String,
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionFact {
    pub text: String,
    pub source_ref: String,
    #[serde(default)]
    pub event_date: Option<String>,
    #[serde(default = "default_source_basis")]
    pub basis: String,
    #[serde(default)]
    pub quote: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub topics: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct TopicsRegistry {
    #[serde(default)]
    pub canonical: BTreeMap<String, Vec<String>>,
}

impl TopicsRegistry {
    fn group(&self, term: &str) -> Option<(&String, &Vec<String>)> {
        let term = normalize_topic(term);
        self.canonical
            .get_key_value(&term)
            .or_else(|| {
                self.canonical
                    .iter()
                    .find(|(key, _)| normalize_topic(key) == term)
            })
            .or_else(|| {
                self.canonical
                    .iter()
                    .find(|(_, aliases)| aliases.iter().any(|alias| normalize_topic(alias) == term))
            })
    }

    pub fn expand_term(&self, term: &str, max_extra: usize) -> Vec<String> {
        let Some((canonical, aliases)) = self.group(term) else {
            return Vec::new();
        };
        let mut seen = HashSet::from([normalize_topic(term)]);
        std::iter::once(canonical)
            .chain(aliases)
            .map(|label| normalize_topic(label))
            .filter(|label| !label.is_empty() && seen.insert(label.clone()))
            .take(max_extra)
            .collect()
    }
}

pub(crate) fn normalize_topic(label: &str) -> String {
    label
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionIndexEntry {
    pub session_id: String,
    pub date: String,
    pub title: String,
    pub raw_rel_path: String,
    #[serde(default)]
    pub pruned_rel_path: Option<String>,
    pub host: String,
    #[serde(default)]
    pub event_at: Option<String>,
    #[serde(default)]
    pub recorded_at: Option<String>,
    #[serde(default)]
    pub dreamed_at: Option<String>,
    #[serde(default)]
    pub key_facts: Vec<SessionFact>,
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
    #[serde(default)]
    pub pushed_blocks: Vec<String>,
    /// SessionStart already injected the startup note into this host session,
    /// so the first PreInvocation must not inject it a second time.
    #[serde(default)]
    pub startup_delivered: bool,
    /// Top directory of the Git worktree the session started in, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree: Option<String>,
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
    pub role: String, // "user" | "assistant"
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

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PruneRange {
    pub start_block: String,
    pub end_block: String,
    #[serde(default)]
    pub continue_from: Option<String>,
    #[serde(default)]
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PruneResult {
    pub pruned_rel_path: String,
    pub removed_blocks: usize,
    pub skipped_protected: Vec<String>,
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

    pub fn pending_path(&self) -> PathBuf {
        self.root.join("pending.json")
    }

    pub fn active_state_path(&self) -> PathBuf {
        self.root.join("state").join("active_sessions.json")
    }

    pub fn index_meta_path(&self) -> PathBuf {
        self.root.join("state").join("index_meta.json")
    }

    pub fn topics_path(&self) -> PathBuf {
        self.root.join("state").join("topics.toml")
    }

    pub fn load_topics_registry(&self) -> TopicsRegistry {
        self.read_topics_registry().unwrap_or_default()
    }

    fn read_topics_registry(&self) -> Result<TopicsRegistry> {
        match fs::read_to_string(self.topics_path()) {
            Ok(raw) => Ok(toml::from_str(&raw)?),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(TopicsRegistry::default()),
            Err(err) => Err(err.into()),
        }
    }

    pub fn save_topics_registry(&self, reg: &TopicsRegistry) -> Result<()> {
        atomic_write(&self.topics_path(), toml::to_string_pretty(reg)?.as_bytes())
    }

    /// Add aliases under the caller's project lock, returning the number of new aliases.
    pub fn merge_topic_aliases(&self, updates: &[(String, Vec<String>)]) -> Result<usize> {
        if updates.is_empty() {
            return Ok(0);
        }
        let mut reg = self.read_topics_registry()?;
        let mut added = 0;
        for (canonical, aliases) in updates {
            let canonical = normalize_topic(canonical);
            if canonical.is_empty() {
                continue;
            }
            let key = reg
                .canonical
                .keys()
                .find(|key| normalize_topic(key) == canonical)
                .cloned()
                .unwrap_or_else(|| canonical.clone());
            let mut seen: HashSet<_> = reg
                .canonical
                .get(&key)
                .into_iter()
                .flatten()
                .map(|alias| normalize_topic(alias))
                .collect();
            seen.insert(canonical);
            let new: Vec<_> = aliases
                .iter()
                .map(|alias| normalize_topic(alias))
                .filter(|alias| !alias.is_empty() && seen.insert(alias.clone()))
                .collect();
            if !new.is_empty() {
                added += new.len();
                reg.canonical.entry(key).or_default().extend(new);
            }
        }
        if added > 0 {
            self.save_topics_registry(&reg)?;
        }
        Ok(added)
    }

    pub fn top_canonical_topics(&self, limit: usize) -> Vec<(String, usize)> {
        let reg = self.load_topics_registry();
        let mut sessions_by_topic: BTreeMap<_, HashSet<_>> = reg
            .canonical
            .keys()
            .map(|key| normalize_topic(key))
            .filter(|key| !key.is_empty())
            .map(|key| (key, HashSet::new()))
            .collect();
        for entry in self.load_index_meta().unwrap_or_default().sessions {
            for label in entry.key_facts.iter().flat_map(|fact| &fact.topics) {
                let label = normalize_topic(label);
                if !label.is_empty() {
                    let canonical = reg
                        .group(&label)
                        .map_or(label, |(key, _)| normalize_topic(key));
                    sessions_by_topic
                        .entry(canonical)
                        .or_default()
                        .insert(entry.session_id.clone());
                }
            }
        }
        let mut topics: Vec<_> = sessions_by_topic
            .into_iter()
            .map(|(label, sessions)| (label, sessions.len()))
            .collect();
        topics.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        topics.truncate(limit);
        topics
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
        fs::create_dir_all(self.root.join("pruned"))?;
        fs::create_dir_all(self.root.join("state"))?;
        if !self.index_path().exists() {
            // Only INDEX.md lost: re-render it rather than resetting the rules behind it.
            let meta = self.load_index_meta()?;
            self.write_index_and_meta(&meta)?;
        }
        if !self.pending_path().exists() {
            atomic_write(&self.pending_path(), b"[]\n")?;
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

    pub fn load_pending(&self) -> Result<Vec<PendingChange>> {
        let p = self.pending_path();
        if !p.exists() {
            return Ok(Vec::new());
        }
        let raw = fs::read_to_string(&p)?;
        let mut items: Vec<PendingChange> = serde_json::from_str(&raw).unwrap_or_default();
        sort_pending_newest_first(&mut items);
        Ok(items)
    }

    pub fn save_pending(&self, items: &mut Vec<PendingChange>) -> Result<()> {
        sort_pending_newest_first(items);
        let json = serde_json::to_string_pretty(items)?;
        atomic_write(&self.pending_path(), json.as_bytes())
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

    /// Called under the project lock, alongside the hook's session update.
    pub fn record_pushed_blocks(&self, host_key: &str, keys: &[String]) -> Result<()> {
        let mut state = self.load_active_state()?;
        let rec = state
            .by_host_key
            .get_mut(host_key)
            .ok_or_else(|| anyhow!("找不到活动会话: {host_key}"))?;
        for key in keys {
            rec.pushed_blocks.retain(|old| old != key);
            rec.pushed_blocks.push(key.clone());
        }
        let excess = rec.pushed_blocks.len().saturating_sub(64);
        rec.pushed_blocks.drain(..excess);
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
        meta.sessions.insert(
            0,
            SessionIndexEntry {
                session_id: session_id.clone(),
                date: now.format("%Y-%m-%d").to_string(),
                title: parsed.title.clone(),
                raw_rel_path: rel_path.clone(),
                pruned_rel_path: None,
                host: host.to_string(),
                event_at: Some(now.to_rfc3339()),
                recorded_at: Some(Utc::now().to_rfc3339()),
                dreamed_at: None,
                key_facts: Vec::new(),
                entities: Vec::new(),
            },
        );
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
            pushed_blocks: Vec::new(),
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
        raw.push_str(&format!(
            "### {} [{}]\n{}\n\n",
            block.block_id, block.timestamp, block.content
        ));
        atomic_write(&abs_path, raw.as_bytes())?;
        let mut meta = self.load_index_meta()?;
        if let Some(entry) = meta
            .sessions
            .iter_mut()
            .find(|s| s.session_id == rec.session_id)
        {
            let mut index_changed =
                entry.dreamed_at.take().is_some() | entry.pruned_rel_path.take().is_some();
            let scan = if content.len() > 16_000 && content.chars().nth(16_000).is_some() {
                let end = content
                    .char_indices()
                    .nth(8_000)
                    .map_or(content.len(), |(i, _)| i);
                &content[..end]
            } else {
                content
            };
            index_changed |= entry.merge_entities(extract_engineering_entities(scan));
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

    pub fn append_change_line_to_session(
        &self,
        session_rel_path: &str,
        change: &PendingChange,
    ) -> Result<()> {
        let mut line = format!(
            "- [PENDING | {} | {} | id:{}] 第 {} 轮 ({})",
            change.kind.label(),
            change.user_timestamp,
            change.id,
            change.round,
            change.block_id
        );
        if let Some(target) = &change.target_rule {
            line.push_str(&change_field("目标", target));
        }
        if let Some(note) = &change.note {
            line.push_str(&change_field("备注", note));
        }
        line.push_str(&format!(" | 打标时间: {}", change.created_at));
        if let Some(id) = &change.supersedes {
            line.push_str(&format!(" | 取代: {id}"));
        }
        self.append_session_records(session_rel_path, &line)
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

    pub fn validate_source_ref(
        &self,
        source_ref: &str,
        require_user_block: bool,
    ) -> std::result::Result<(String, String), String> {
        let (path, blocks) = self.validated_source_blocks(source_ref, require_user_block)?;
        let ids: Vec<_> = blocks.iter().map(|block| block.block_id.as_str()).collect();
        Ok((path, ids.join("+")))
    }

    pub(crate) fn validated_source_blocks(
        &self,
        source_ref: &str,
        require_user_block: bool,
    ) -> std::result::Result<(String, Vec<MessageBlock>), String> {
        let (path, ids) = parse_source_ref_blocks(source_ref)
            .ok_or_else(|| format!("无效的会话来源: {source_ref}"))?;
        let absolute = self
            .resolve_memory_file(&path)
            .map_err(|err| err.to_string())?;
        let parsed = read_and_parse_session(&absolute).map_err(|err| err.to_string())?;
        let positions = ids
            .iter()
            .map(|id| {
                parsed.blocks.iter().position(|block| block.block_id == *id)
                    .ok_or_else(|| format!("来源块不存在: {source_ref}"))
            })
            .collect::<std::result::Result<Vec<_>, _>>()?;
        match positions.as_slice() {
            [first, second] if parsed.blocks[*first].role == "assistant"
                && parsed.blocks[*second].role == "user"
                && first < second
                && parsed.blocks[first + 1..*second].iter().all(|block| block.role != "user") => {}
            [_, _] => return Err(format!("复合来源必须引用助手提议及其后的第一条用户消息: {source_ref}")),
            [i] if require_user_block && parsed.blocks[*i].role != "user" => {
                return Err(format!("来源必须是用户块: {source_ref}"));
            }
            _ => {}
        }
        Ok((path, positions.into_iter().map(|i| parsed.blocks[i].clone()).collect()))
    }

    pub(crate) fn resolve_memory_file(&self, relative: &str) -> Result<PathBuf> {
        if !is_safe_relative_path(relative) {
            return Err(anyhow!("无效的记忆路径: {relative}"));
        }
        let root = self.root.canonicalize()?;
        let base = match relative.split_once('/') {
            Some((kind @ ("sessions" | "pruned"), _)) => root.join(kind),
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

    pub fn mark_session_dreamed(&self, session_id: &str, at: DateTime<Utc>) -> Result<()> {
        let mut meta = self.load_index_meta()?;
        let entry = meta
            .sessions
            .iter_mut()
            .find(|s| s.session_id == session_id)
            .ok_or_else(|| anyhow!("找不到会话索引: {session_id}"))?;
        entry.dreamed_at = Some(at.to_rfc3339());
        self.write_index_and_meta(&meta)
    }

    pub fn protected_blocks_for_session(&self, session_id: &str) -> Result<BTreeSet<String>> {
        let mut protected = BTreeSet::new();
        // 1. Referenced by rules or indexed facts
        let meta = self.load_index_meta()?;
        let entry = meta.sessions.iter().find(|s| s.session_id == session_id);
        if let Some(entry) = entry {
            let raw_path = entry.raw_rel_path.replace('\\', "/");
            let sources = meta
                .rules
                .iter()
                .map(|r| &r.source_ref)
                .chain(meta.retired_rules.iter().map(|r| &r.source_ref))
                .chain(meta.candidate_rules.iter().map(|r| &r.source_ref))
                .chain(
                    meta.sessions
                        .iter()
                        .flat_map(|s| s.key_facts.iter())
                        .map(|f| &f.source_ref),
                );
            for source in sources {
                if let Some((path, blocks)) = parse_source_ref_blocks(source) {
                    if path == raw_path {
                        protected.extend(blocks);
                    }
                }
            }
        }
        // 2. Referenced by pending.json
        for p in self.load_pending()? {
            if p.session_id == session_id {
                protected.insert(p.block_id);
            }
        }
        // 3. Referenced in session's own 变更区
        if let Some(entry) = entry {
            let abs = self.root.join(&entry.raw_rel_path);
            if abs.exists() {
                let parsed = read_and_parse_session(&abs)?;
                for line in &parsed.change_lines {
                    for reference in line.split('#').skip(1) {
                        let id = reference
                            .split(|c: char| !c.is_ascii_alphanumeric() && c != '-')
                            .next()
                            .unwrap_or("");
                        if is_block_id(id) {
                            protected.insert(id.to_string());
                        }
                    }
                    for part in line.split('(').skip(1) {
                        if let Some((id, _)) = part.split_once(')') {
                            if is_block_id(id.trim()) {
                                protected.insert(id.trim().to_string());
                            }
                        }
                    }
                }
            }
        }
        Ok(protected)
    }

    /// Deterministic delete-only pruning: NEVER alters raw session file!
    /// Writes pruned reading copy to `pruned/<YYYY-MM>/<session_id>.md` with deterministic
    /// continuation markers and hard protection for all rule/change-referenced blocks.
    pub fn apply_deterministic_prune(
        &self,
        session_id: &str,
        ranges: &[PruneRange],
    ) -> Result<PruneResult> {
        let mut meta = self.load_index_meta()?;
        let entry = meta
            .sessions
            .iter()
            .find(|s| s.session_id == session_id)
            .cloned()
            .ok_or_else(|| anyhow!("找不到会话索引: {}", session_id))?;

        let raw_rel = entry.raw_rel_path.replace('\\', "/");
        let raw_suffix = raw_rel
            .strip_prefix("sessions/")
            .filter(|_| is_safe_relative_path(&raw_rel))
            .ok_or_else(|| anyhow!("无效的原话路径: {raw_rel}"))?;
        let raw_abs = self.resolve_memory_file(&raw_rel)?;
        let parsed = read_and_parse_session(&raw_abs)?;
        let protected = self.protected_blocks_for_session(session_id)?;

        // Map block_id -> index
        let id_to_idx: HashMap<&str, usize> = parsed
            .blocks
            .iter()
            .enumerate()
            .map(|(i, b)| (b.block_id.as_str(), i))
            .collect();

        let mut deleted_mask = vec![false; parsed.blocks.len()];
        let mut skipped_protected = Vec::new();

        for r in ranges {
            let &s_idx = id_to_idx
                .get(r.start_block.as_str())
                .ok_or_else(|| anyhow!("剪辑起始块不存在: {}", r.start_block))?;
            let &e_idx = id_to_idx
                .get(r.end_block.as_str())
                .ok_or_else(|| anyhow!("剪辑结束块不存在: {}", r.end_block))?;
            let (lo, hi) = if s_idx <= e_idx {
                (s_idx, e_idx)
            } else {
                (e_idx, s_idx)
            };
            for idx in lo..=hi {
                let block = &parsed.blocks[idx];
                let bid = &block.block_id;
                if protected.contains(bid) || block.role == "user" {
                    if !skipped_protected.contains(bid) {
                        skipped_protected.push(bid.clone());
                    }
                } else {
                    deleted_mask[idx] = true;
                }
            }
        }

        // Render pruned markdown directly from authoritative raw blocks (zero rewriting!).
        let mut out = String::new();
        out.push_str(&format!("# {}（精简阅读版）\n\n", parsed.title));
        out.push_str(&format!(
            "- session_id: `{}`\n- host: `{}`\n- started_at: `{}`\n- raw_source: `{}`\n\n",
            parsed.session_id, parsed.host, parsed.started_at, entry.raw_rel_path
        ));
        out.push_str("## 变更区\n\n");
        if parsed.change_lines.is_empty() {
            out.push_str("（无）\n\n");
        } else {
            for line in &parsed.change_lines {
                out.push_str(line);
                out.push('\n');
            }
            out.push('\n');
        }

        out.push_str("## 会话原话（只删不改精简版）\n\n");
        let mut removed_blocks = 0usize;
        let mut last_kept_id: Option<String> = None;
        let mut i = 0usize;
        while i < parsed.blocks.len() {
            if !deleted_mask[i] {
                let b = &parsed.blocks[i];
                out.push_str(&format!(
                    "### {} [{}]\n{}\n\n",
                    b.block_id, b.timestamp, b.content
                ));
                last_kept_id = Some(b.block_id.clone());
                i += 1;
            } else {
                let start_i = i;
                while i < parsed.blocks.len() && deleted_mask[i] {
                    i += 1;
                }
                let end_i = i - 1;
                let count = end_i - start_i + 1;
                removed_blocks += count;
                let start_id = &parsed.blocks[start_i].block_id;
                let end_id = &parsed.blocks[end_i].block_id;
                let anchor = match &last_kept_id {
                    Some(prev) => format!("接续自 {}", prev),
                    None => "接续自 会话起点".to_string(),
                };
                if start_id == end_id {
                    out.push_str(&format!(
                        "> [已省略：{}（共 1 段），{}]\n\n",
                        start_id, anchor
                    ));
                } else {
                    out.push_str(&format!(
                        "> [已省略：{} ~ {}（共 {} 段），{}]\n\n",
                        start_id, end_id, count, anchor
                    ));
                }
            }
        }

        let pruned_rel = format!("pruned/{raw_suffix}");
        let pruned_abs = self.root.join(&pruned_rel);
        let pruned_root = self.root.join("pruned");
        fs::create_dir_all(&pruned_root)?;
        let expected_root = self.root.canonicalize()?.join("pruned");
        let parent = pruned_abs
            .parent()
            .ok_or_else(|| anyhow!("无效的精简版路径"))?;
        if pruned_root.canonicalize()? != expected_root {
            return Err(anyhow!("精简版目录指向项目外部"));
        }
        if let Some(existing) = parent.ancestors().find(|dir| dir.exists()) {
            if !existing.canonicalize()?.starts_with(&expected_root) {
                return Err(anyhow!("精简版路径越界: {pruned_rel}"));
            }
        }
        atomic_write(&pruned_abs, out.as_bytes())?;

        // Update index metadata with pruned path
        if let Some(item) = meta
            .sessions
            .iter_mut()
            .find(|s| s.session_id == session_id)
        {
            item.pruned_rel_path = Some(pruned_rel.clone());
            item.dreamed_at = Some(Utc::now().to_rfc3339());
        }
        self.write_index_and_meta(&meta)?;

        Ok(PruneResult {
            pruned_rel_path: pruned_rel,
            removed_blocks,
            skipped_protected,
        })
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
    #[serde(default)]
    pub candidate_rules: Vec<CandidateRule>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub inactive_rule_sources: BTreeSet<String>,
}

impl IndexMeta {
    pub(crate) fn retire_rule(
        &mut self,
        id: &str,
        superseded_by: Option<String>,
        reason: Option<String>,
        now: DateTime<Utc>,
    ) -> bool {
        let Some(index) = self.rules.iter().position(|rule| rule.id == id) else {
            return false;
        };
        let rule = self.rules.remove(index);
        self.retired_rules.push(RetiredRule {
            id: rule.id,
            text: rule.text,
            source_ref: rule.source_ref,
            retired_at: now.to_rfc3339(),
            superseded_by,
            reason,
            version: rule.version,
        });
        true
    }
}

pub fn sort_pending_newest_first(items: &mut [PendingChange]) {
    items.sort_by(|a, b| {
        b.user_timestamp
            .cmp(&a.user_timestamp)
            .then_with(|| b.created_at.cmp(&a.created_at))
    });
}

pub fn render_index_markdown(project_name: &str, meta: &IndexMeta) -> String {
    let mut out = String::new();
    out.push_str(&format!("# {} · 项目记忆总目录\n\n", project_name));
    out.push_str("## 长期规则\n\n");
    if meta.rules.is_empty() {
        out.push_str("（暂无沉淀的长期规则）\n\n");
    } else {
        for r in &meta.rules {
            out.push_str(&format!(
                "- **{}** {} `[来源: {} | 更新: {}]`\n",
                r.id, r.text, r.source_ref, r.updated_at
            ));
        }
        out.push('\n');
    }

    out.push_str("## 会话目录\n\n");
    if meta.sessions.is_empty() {
        out.push_str("（暂无会话记录）\n");
    } else {
        for s in &meta.sessions {
            out.push_str(&format!("- {} | [{}] {}", s.date, s.host, s.title));
            if !s.key_facts.is_empty() {
                out.push_str(&format!(" | {} 条事实", s.key_facts.len()));
            }
            match &s.pruned_rel_path {
                Some(pruned) => out.push_str(&format!(
                    " | [精简版]({}) | [原话]({})\n",
                    pruned, s.raw_rel_path
                )),
                None => out.push_str(&format!(" | [原话]({})\n", s.raw_rel_path)),
            }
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
    for b in &session.blocks {
        out.push_str(&format!(
            "### {} [{}]\n{}\n\n",
            b.block_id, b.timestamp, b.content
        ));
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

    ParsedSession {
        session_id,
        host,
        host_session_id,
        started_at,
        worktree,
        branch,
        title,
        change_lines,
        blocks: layout
            .into_iter()
            .map(|span| {
                let role = if span.id.starts_with('U') {
                    "user"
                } else {
                    "assistant"
                };
                let body = &raw[span.body..span.end];
                // Writers add two line endings after each block. Preserve all body whitespace.
                let content = body
                    .strip_suffix("\n\n")
                    .or_else(|| body.strip_suffix("\r\n\r\n"))
                    .unwrap_or(body);
                MessageBlock {
                    round: parse_round_from_block_id(&span.id),
                    block_id: span.id,
                    timestamp: span.timestamp,
                    role: role.to_string(),
                    content: content.to_string(),
                }
            })
            .collect(),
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
    let mut pruned = false;
    let mut blocks: Vec<BlockSpan> = Vec::new();
    let mut offset = 0;
    for (index, chunk) in raw.split_inclusive('\n').enumerate() {
        let start = offset;
        offset += chunk.len();
        let line = chunk.trim_end_matches(['\r', '\n']);
        if transcript.is_none() {
            match line.trim() {
                "## 会话原话" => transcript = Some(start),
                "## 会话原话（只删不改精简版）" => {
                    transcript = Some(start);
                    pruned = true;
                }
                _ => {}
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
        } else if pruned
            && line.starts_with("> [已省略：")
            && line.ends_with(']')
            && (raw[..start].ends_with("\n\n") || raw[..start].ends_with("\r\n\r\n"))
            && raw[offset..]
                .trim_start_matches(['\r', '\n'])
                .lines()
                .next()
                .is_none_or(|next| {
                    next.strip_prefix("### ")
                        .and_then(parse_block_header)
                        .is_some()
                })
        {
            if let Some(previous) = blocks.last_mut() {
                previous.end = previous.end.min(start);
            }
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

pub fn parse_source_ref_blocks(source_ref: &str) -> Option<(String, Vec<String>)> {
    let normalized = source_ref.trim().replace('\\', "/");
    let (path, fragment) = normalized.split_once('#')?;
    if !path.starts_with("sessions/") || !path.ends_with(".md") || !is_safe_relative_path(path) {
        return None;
    }
    let ids: Vec<_> = fragment.split('+').collect();
    let valid = match ids.as_slice() {
        [id] => is_block_id(id),
        [assistant, user] => {
            assistant.starts_with('A') && user.starts_with('U')
                && is_block_id(assistant) && is_block_id(user)
        }
        _ => false,
    };
    valid.then(|| (path.to_string(), ids.into_iter().map(str::to_string).collect()))
}

fn default_source_basis() -> String {
    "user_stated".into()
}

pub fn source_ref_basis(source_ref: &str) -> &'static str {
    match parse_source_ref_blocks(source_ref) {
        Some((_, ids)) if ids.len() == 2 => "user_ratified",
        Some((_, ids)) if ids[0].starts_with('U') => "user_stated",
        Some(_) => "assistant_only",
        None => "",
    }
}

pub(crate) fn collapse_whitespace(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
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

fn numeric_tokens(text: &str) -> impl Iterator<Item = &str> {
    text.split(|c: char| !c.is_ascii_alphanumeric() && !matches!(c, '_' | '.' | '%' | 'µ' | 'μ' | '°'))
        .map(|part| part.trim_end_matches('.'))
        .filter(|part| {
            let number = part.strip_prefix(['v', 'V']).unwrap_or(part);
            number.strip_prefix('.').unwrap_or(number).as_bytes().first().is_some_and(u8::is_ascii_digit)
                && (number.len() > 1 || part.len() > number.len())
        })
}

pub fn verify_extractive_anchor(
    source_text: &str,
    claim_text: &str,
    quote: Option<&str>,
) -> std::result::Result<(), String> {
    verify_extractive_anchor_with_year(source_text, claim_text, quote, None)
}

pub(crate) fn verify_extractive_anchor_with_year(
    source_text: &str,
    claim_text: &str,
    quote: Option<&str>,
    anchored_year: Option<&str>,
) -> std::result::Result<(), String> {
    let quote = collapse_whitespace(quote.unwrap_or_default());
    if quote.is_empty() || quote.chars().count() > 120 {
        return Err("quote 必须包含 1–120 个字符".into());
    }
    if !collapse_whitespace(source_text).to_ascii_lowercase().contains(&quote.to_ascii_lowercase()) {
        return Err("quote 必须逐字出现在来源块中".into());
    }
    let numbers: BTreeSet<_> = numeric_tokens(source_text).map(str::to_ascii_lowercase).collect();
    for token in numeric_tokens(claim_text) {
        if Some(token) != anchored_year && !numbers.contains(&token.to_ascii_lowercase()) {
            return Err(format!("来源块缺少数字: {token}"));
        }
    }
    Ok(())
}

pub fn is_pasted_content(text: &str) -> bool {
    let mut fence = None;
    let mut fenced_chars = 0;
    let mut log_lines = 0;
    let mut has_external_marker = false;
    for line in text.lines() {
        let trimmed = line.trim();
        if let Some(marker) = fence {
            if trimmed.starts_with(marker) {
                fence = None;
            } else {
                fenced_chars += line.chars().count() + 1;
            }
        } else if let Some(marker) = ["```", "~~~"].into_iter().find(|m| trimmed.starts_with(m)) {
            fence = Some(marker);
        }
        let lower = trimmed.to_ascii_lowercase();
        let timestamped = parse_log_timestamp(trimmed);
        if timestamped || ["at ", "file \"", "traceback ", "caused by:", "error ", "error:",
            "warn ", "warn:", "info ", "debug ", "trace ", "exception ", "[error]",
            "[warn]", "[info]", "[debug]", "[trace]"]
            .iter().any(|prefix| lower.starts_with(prefix))
        {
            log_lines += 1;
        }
        has_external_marker |= trimmed.starts_with('>') || lower.contains("https://") || lower.contains("http://");
    }
    fenced_chars >= 400 || log_lines >= 6 || (has_external_marker && text.chars().count() >= 1200)
}

fn parse_log_timestamp(line: &str) -> bool {
    let bytes = line.trim_start_matches('[').as_bytes();
    matches!(bytes, [a, b, b':', c, d, ..] if [a, b, c, d].into_iter().all(u8::is_ascii_digit))
        || matches!(bytes, [a, b, c, d, b'-', ..] if [a, b, c, d].into_iter().all(u8::is_ascii_digit))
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
    fn topics_registry_preserves_aliases_and_counts_distinct_sessions() {
        let tmp = tempfile::tempdir().unwrap();
        let store = ProjectStore::new(tmp.path(), "topics", "Topics");
        assert_eq!(store.load_topics_registry(), TopicsRegistry::default());
        let reg = TopicsRegistry {
            canonical: BTreeMap::from([
                ("Hobbies".into(), vec!["Crafts".into()]),
                ("travel".into(), vec![]),
            ]),
        };
        store.save_topics_registry(&reg).unwrap();
        assert_eq!(store.topics_path(), store.root.join("state/topics.toml"));
        assert_eq!(store.load_topics_registry(), reg);
        let guard = store.lock().unwrap();
        let updates = [(
            " HOBBIES ".into(),
            vec![
                " crafts ".into(),
                " Interests ".into(),
                "INTERESTS".into(),
                " Hobbies ".into(),
                " ".into(),
            ],
        )];
        assert_eq!(store.merge_topic_aliases(&updates).unwrap(), 1);
        assert_eq!(store.merge_topic_aliases(&updates).unwrap(), 0);
        drop(guard);
        let merged = store.load_topics_registry();
        assert_eq!(merged.canonical["Hobbies"], ["Crafts", "interests"]);
        assert_eq!(merged.expand_term("HoBbies", 4), ["crafts", "interests"]);
        assert_eq!(merged.expand_term(" INTERESTS ", 4), ["hobbies", "crafts"]);
        assert_eq!(merged.expand_term("CRAFTS", 1), ["hobbies"]);
        assert!(merged.expand_term("other", 4).is_empty());
        assert!(merged.expand_term("crafts", 0).is_empty());

        let at = parse_flexible_timestamp("2026-01-01").unwrap();
        for id in ["first", "second"] {
            store.append_message("codex", id, "user", id, at).unwrap();
        }
        let mut meta = store.load_index_meta().unwrap();
        let legacy: SessionFact = serde_json::from_value(serde_json::json!({
            "text": "Legacy fact", "source_ref": "sessions/example.md#U1"
        }))
        .unwrap();
        assert!(legacy.topics.is_empty());
        assert!(serde_json::to_value(&legacy)
            .unwrap()
            .get("topics")
            .is_none());
        let mut fact = legacy;
        fact.topics = vec!["Crafts".into(), "hobbies".into(), "new topic".into()];
        meta.sessions[0].key_facts = vec![fact.clone(), fact.clone()];
        fact.topics = vec!["INTERESTS".into()];
        meta.sessions[1].key_facts.push(fact);
        store.write_index_and_meta(&meta).unwrap();
        assert_eq!(
            store.top_canonical_topics(3),
            vec![
                ("hobbies".to_string(), 2),
                ("new topic".to_string(), 1),
                ("travel".to_string(), 0),
            ]
        );
        assert_eq!(store.top_canonical_topics(1), vec![("hobbies".to_string(), 2)]);

        fs::write(store.topics_path(), "[broken").unwrap();
        assert_eq!(store.load_topics_registry(), TopicsRegistry::default());
    }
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
    fn append_indexes_both_roles_preserves_dreaming_and_limits_entities() {
        let tmp = tempfile::tempdir().unwrap();
        let store = ProjectStore::new(tmp.path(), "demo", "Demo");
        let at = Utc.with_ymd_and_hms(2026, 12, 6, 10, 0, 0).unwrap();
        store
            .append_message("codex", "append", "user", "Use QueueStore", at)
            .unwrap();
        let mut meta = store.load_index_meta().unwrap();
        meta.sessions[0].entities.push("Dream Entity".into());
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
            ["QueueStore", "Dream Entity", "assistant_probe"]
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
            &["QueueStore", "Dream Entity", "assistant_probe"]
        );
        assert_eq!(entities.last().map(String::as_str), Some("probe_item_2_12"));
    }

    #[test]
    fn active_session_pushes_default_for_legacy_state_and_keep_recent_keys() {
        let tmp = tempfile::tempdir().unwrap();
        let store = ProjectStore::new(tmp.path(), "demo", "Demo");
        let rec = store
            .get_or_create_session("pi", "legacy", Utc::now())
            .unwrap();
        let mut legacy = serde_json::to_value(rec).unwrap();
        legacy.as_object_mut().unwrap().remove("pushed_blocks");
        let rec: ActiveSessionRecord = serde_json::from_value(legacy).unwrap();
        assert!(rec.pushed_blocks.is_empty());
        let keys: Vec<_> = (1..=65).map(|i| format!("prior#U{i}")).collect();
        store.record_pushed_blocks("pi:legacy", &keys).unwrap();
        store
            .record_pushed_blocks("pi:legacy", &keys[1..2])
            .unwrap();
        let state = store.load_active_state().unwrap();
        let pushed = &state.by_host_key["pi:legacy"].pushed_blocks;
        assert_eq!(pushed.len(), 64);
        assert_eq!(pushed[0], "prior#U3");
        assert_eq!(pushed[63], "prior#U2");
    }

    #[test]
    fn ratified_source_requires_the_next_user_and_protects_every_block() {
        let tmp = tempfile::tempdir().unwrap();
        let store = ProjectStore::new(tmp.path(), "demo", "Demo");
        let at = Utc.with_ymd_and_hms(2026, 12, 6, 10, 0, 0).unwrap();
        for turn in 1..=6 {
            store.append_message("codex", "ratified", "user", &format!("User turn {turn}"), at).unwrap();
            store.append_message("codex", "ratified", "assistant", &format!("Proposal {turn}"), at).unwrap();
            if turn == 5 {
                store.append_message("codex", "ratified", "assistant", "Additional context", at).unwrap();
            }
        }
        let baseline = store.load_index_meta().unwrap();
        let entry = &baseline.sessions[0];
        let path = &entry.raw_rel_path;
        let source_ref = format!("{path}#A5+U6");
        assert_eq!(parse_source_ref_blocks(&source_ref), Some((path.clone(), vec!["A5".into(), "U6".into()])));
        assert_eq!(source_ref_basis(&source_ref), "user_ratified");
        assert_eq!(source_ref_basis(&format!("{path}#U6")), "user_stated");
        assert_eq!(store.validate_source_ref(&source_ref, true).unwrap(), (path.clone(), "A5+U6".into()));
        for fragment in ["A5", "A1+U5", "A5+U5", "A99+U6", "A5+U99", "U6+A5", "A5+U6+U5"] {
            assert!(store.validate_source_ref(&format!("{path}#{fragment}"), true).is_err(), "{fragment}");
        }
        let fact = SessionFact {
            text: "Proposal 5 accepted".into(), source_ref: source_ref.clone(), event_date: None,
            basis: "user_ratified".into(), quote: Some("Proposal 5".into()),
            topics: Vec::new(),
        };
        let rule = LongTermRule {
            id: "R1".into(), text: fact.text.clone(), source_ref: source_ref.clone(),
            updated_at: at.date_naive().to_string(), basis: fact.basis.clone(), quote: fact.quote.clone(),
            ..Default::default()
        };
        let raw = fs::read(store.root.join(path)).unwrap();
        for kind in ["fact", "active", "retired", "candidate"] {
            let mut meta = baseline.clone();
            match kind {
                "fact" => meta.sessions[0].key_facts.push(fact.clone()),
                "active" => meta.rules.push(rule.clone()),
                "retired" => {
                    meta.rules.push(rule.clone());
                    assert!(meta.retire_rule("R1", None, None, at));
                }
                "candidate" => meta.candidate_rules.push(CandidateRule {
                    id: rule.id.clone(), text: rule.text.clone(), source_ref: source_ref.clone(),
                    basis: fact.basis.clone(), quote: fact.quote.clone(), reason: "ratified".into(),
                    supersedes_rule_id: None, created_at: at.to_rfc3339(),
                }),
                _ => unreachable!(),
            }
            store.write_index_and_meta(&meta).unwrap();
            let pruned = store.apply_deterministic_prune(&entry.session_id, &[PruneRange {
                start_block: "A5".into(), end_block: "U6".into(), continue_from: None, reason: None,
            }]).unwrap();
            assert_eq!(pruned.removed_blocks, 1, "{kind}");
            assert_eq!(pruned.skipped_protected, ["A5", "U6"], "{kind}");
            let visible = fs::read_to_string(store.root.join(pruned.pruned_rel_path)).unwrap();
            assert!(visible.contains("Proposal 5"), "{kind}");
            assert!(!visible.contains("Additional context"), "{kind}");
        }
        assert_eq!(fs::read(store.root.join(path)).unwrap(), raw);
    }

    #[test]
    fn extractive_anchor_checks_whitespace_case_length_and_whole_numeric_tokens() {
        let source = "Use\n  PORT 8080 and v2.3 with 3.14, .5, 24ms and 16000.";
        assert!(verify_extractive_anchor(source, "Use port 8080 with v2.3, 3.14, .5, 24ms and 16000", Some("use  port 8080")).is_ok());
        for claim in ["port 808", "port 80", "port 8090", "v2.4", "3.15", ".6", "24s", "1600"] {
            assert!(verify_extractive_anchor(source, claim, Some("PORT 8080")).is_err(), "{claim}");
        }
        for quote in [None, Some("   "), Some("Port 8090"), Some("Use PORT 8080 with")] {
            assert!(verify_extractive_anchor(source, "port 8080", quote).is_err(), "{quote:?}");
        }
        let long = "中".repeat(121);
        assert!(verify_extractive_anchor(&long, "", Some(&long)).is_err());
        assert!(verify_extractive_anchor(&long, "", Some(&"中".repeat(120))).is_ok());
    }

    #[test]
    fn pasted_material_uses_code_log_and_long_external_text_thresholds() {
        assert!(is_pasted_content(&format!("Example\n```rust\n{}\n```", "字".repeat(400))));
        assert!(is_pasted_content(&"    at example::frame\n".repeat(6)));
        assert!(is_pasted_content(&format!("https://example.org\n{}", "payload".repeat(200))));
        assert!(is_pasted_content(&format!("> {}", "quoted text ".repeat(110))));
        assert!(!is_pasted_content("Use this short snippet:\n```\nprintln!(\"ok\");\n```"));
        assert!(!is_pasted_content(&"ordinary prose ".repeat(100)));
        assert!(!is_pasted_content(&"ERROR short example\n".repeat(5)));
    }

    #[test]
    fn deterministic_prune_protects_referenced_blocks_and_keeps_raw_intact() {
        let tmp = tempfile::tempdir().unwrap();
        let store = ProjectStore::new(tmp.path(), "demo", "Demo");
        let t1 = Utc.with_ymd_and_hms(2026, 12, 6, 10, 0, 0).unwrap();
        let t2 = Utc.with_ymd_and_hms(2026, 12, 6, 10, 1, 0).unwrap();
        let t3 = Utc.with_ymd_and_hms(2026, 12, 6, 10, 2, 0).unwrap();

        store
            .append_message("antigravity", "conv-1", "user", "第一轮重要需求", t1)
            .unwrap();
        store
            .append_message("antigravity", "conv-1", "assistant", "第一轮回复", t1)
            .unwrap();
        store
            .append_message("antigravity", "conv-1", "user", "第二轮报错试错", t2)
            .unwrap();
        store
            .append_message("antigravity", "conv-1", "assistant", "第二轮试错回复", t2)
            .unwrap();
        store
            .append_message("antigravity", "conv-1", "user", "第三轮最终定稿规则", t3)
            .unwrap();

        let state = store.load_active_state().unwrap();
        let rec = state.by_host_key.get("antigravity:conv-1").unwrap();

        // Mark U3 as protected via INDEX rule
        let mut meta = store.load_index_meta().unwrap();
        meta.rules.push(LongTermRule {
            id: "R001".into(),
            text: "最终定稿规则".into(),
            source_ref: format!("{}#U3", rec.session_rel_path),
            updated_at: t3.to_rfc3339(),
            basis: "user_stated".into(),
            quote: None,
            ..Default::default()
        });
        store.write_index_and_meta(&meta).unwrap();

        // Try to prune A1..U3 (should skip U3 because it's protected!)
        let res = store
            .apply_deterministic_prune(
                &rec.session_id,
                &[PruneRange {
                    start_block: "A1".into(),
                    end_block: "U3".into(),
                    continue_from: Some("U1".into()),
                    reason: Some("试错过程".into()),
                }],
            )
            .unwrap();

        assert_eq!(res.removed_blocks, 2); // A1, A2 (all user blocks U2, U3 are protected!)
        assert_eq!(
            res.skipped_protected,
            vec!["U2".to_string(), "U3".to_string()]
        );

        let pruned_text = fs::read_to_string(store.root.join(&res.pruned_rel_path)).unwrap();
        assert!(pruned_text.contains("第一轮重要需求"));
        assert!(pruned_text.contains("第二轮报错试错"));
        assert!(pruned_text.contains("第三轮最终定稿规则"));
        assert!(!pruned_text.contains("第一轮回复"));
        assert!(!pruned_text.contains("第二轮试错回复"));

        // Raw file must remain 100% untouched!
        let raw_text = fs::read_to_string(store.root.join(&rec.session_rel_path)).unwrap();
        assert!(raw_text.contains("第二轮报错试错"));
    }
}
