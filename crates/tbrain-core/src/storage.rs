use crate::config::{atomic_write, write_session};
use crate::gitinfo::{display_path, Worktree};
use crate::origin::{is_host_notice, NOTICE};
use anyhow::{anyhow, Context, Result};
use chrono::{DateTime, NaiveDate, NaiveDateTime, Utc};
use fs2::FileExt;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::path::{Path, PathBuf};
use std::sync::{OnceLock, RwLock};

/// Threshold in bytes of `state/index_meta.json` above which session appends use the O(1)
/// incremental `pending_sessions.jrn` delta journal instead of rewriting full `INDEX.md` +
/// `index_meta.json` on every new session (`BUG-6`). Small projects (`<= ~50` sessions) stay
/// eagerly materialized on disk.
const INDEX_LAZY_BYTES_THRESHOLD: u64 = 16 * 1024;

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
    /// Later user messages that had to say it again.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub repeats: Vec<Repeat>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Repeat {
    pub source_ref: String,
    pub quote: String,
    pub evidence_at: String,
}

fn first_version() -> u32 {
    1
}

impl LongTermRule {
    /// " · 用户已重复纠正 N 次", or nothing.
    pub fn repeat_note(&self) -> String {
        match self.repeats.len() {
            0 => String::new(),
            n => format!(" · 用户已重复纠正 {n} 次"),
        }
    }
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
            repeats: Vec::new(),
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
}

impl SessionIndexEntry {
    pub(crate) fn event_time(&self) -> Option<DateTime<Utc>> {
        self.event_at
            .as_deref()
            .and_then(parse_flexible_timestamp)
            .or_else(|| parse_flexible_timestamp(&self.date))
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
        SessionIndexEntry {
            session_id: self.session_id.clone(),
            date: parse_flexible_timestamp(&self.started_at)
                .map(|at| at.date_naive().to_string())
                .unwrap_or_default(),
            title: self.title.clone(),
            raw_rel_path,
            host: self.host.clone(),
            event_at: Some(self.started_at.clone()),
            recorded_at: None,
        }
    }
}

pub struct ProjectStore {
    pub project_id: String,
    pub project_name: String,
    pub root: PathBuf,
    canonical_root: OnceLock<PathBuf>,
    safe_dirs: RwLock<HashSet<PathBuf>>,
}

impl ProjectStore {
    pub fn new(memory_root: &Path, project_id: &str, project_name: &str) -> Self {
        Self {
            project_id: project_id.to_string(),
            project_name: project_name.to_string(),
            root: memory_root.join(project_id),
            canonical_root: OnceLock::new(),
            safe_dirs: RwLock::new(HashSet::new()),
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

    pub fn segidx_dir(&self) -> PathBuf {
        self.root.join("state").join("segidx")
    }

    fn canonical_root(&self) -> Result<&PathBuf> {
        if let Some(root) = self.canonical_root.get() {
            return Ok(root);
        }
        let canon = self.root.canonicalize()?;
        let _ = self.canonical_root.set(canon);
        Ok(self.canonical_root.get().expect("canonical_root initialized"))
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

    /// Called under the project lock: it may write the index.
    pub fn ensure_initialized(&self) -> Result<()> {
        fs::create_dir_all(self.root.join("sessions"))?;
        // Called before the user's words are stored: a busy index must not stop that.
        let _ = self.refresh_index();
        Ok(())
    }

    pub(crate) fn stale_path(&self) -> PathBuf {
        self.root.join("state/index.stale")
    }

    pub(crate) fn mark_index_stale(&self) -> Result<()> {
        #[cfg(test)]
        crate::config::fault::check()?;
        fs::create_dir_all(self.root.join("state"))?;
        OpenOptions::new().create(true).append(true).open(self.stale_path())?;
        Ok(())
    }

    fn refresh_index(&self) -> Result<()> {
        let stale = self.stale_path().try_exists()?;
        // O(1) fast path for large already-initialized projects whose directories & index_meta
        // have not been modified externally (`BUG-6`).
        if !stale && self.index_path().is_file() {
            if let Ok((sz, _)) = crate::segidx::file_stat(&self.index_meta_path()) {
                if sz > INDEX_LAZY_BYTES_THRESHOLD
                    && crate::segidx::load_valid_rules_snapshot(self).is_some()
                {
                    return Ok(());
                }
            }
        }
        let (meta, complete) = self.index_meta_or_rebuilt(stale)?;
        if self.index_path().is_file() && complete {
            return Ok(());
        }
        let path = self.index_meta_path();
        if !complete && path.is_file() && (!stale || self.stored_index_meta()?.is_none()) {
            let name = format!("index_meta.json.bad-{}", Utc::now().format("%Y%m%dT%H%M%S%fZ"));
            fs::copy(&path, path.with_file_name(name))?;
        }
        self.write_index_and_meta(&meta)
    }

    pub fn load_index_meta(&self) -> Result<IndexMeta> {
        self.index_for_update().or_else(|_| crate::reindex::rebuild(self, IndexMeta::default()))
    }

    // Writers must not overwrite legacy rules when the index cannot even be read.
    pub(crate) fn index_for_update(&self) -> Result<IndexMeta> {
        Ok(self.index_meta_or_rebuilt(self.stale_path().try_exists()?)?.0)
    }

    fn index_meta_or_rebuilt(&self, stale: bool) -> Result<(IndexMeta, bool)> {
        let Some(mut meta) = self.stored_index_meta()? else {
            return Ok((crate::reindex::rebuild(self, IndexMeta::default())?, false));
        };
        if !stale {
            let damaged: HashSet<_> = meta.damaged.iter().filter(|d| d.whole_file)
                .map(|d| self.root.join(&d.file)).collect();
            // Both ways: files that are not listed, and files deleted or moved in an editor.
            let mut files: HashSet<_> = crate::reindex::session_files(self, true)?.into_iter().collect();
            for path in &damaged {
                files.remove(path);
            }
            let complete = meta.sessions.iter().all(|s| {
                let path = self.root.join(&s.raw_rel_path);
                files.remove(&path) || damaged.contains(&path)
            }) && files.is_empty();
            if complete {
                // Older indexes could list an unreadable session alongside its damage record.
                if !damaged.is_empty() {
                    meta.sessions.retain(|s| !damaged.contains(&self.root.join(&s.raw_rel_path)));
                }
                return Ok((meta, true));
            }
        }
        Ok((crate::reindex::rebuild(self, meta)?, false))
    }

    /// The index file as stored (with matching pending incremental sessions overlaid);
    /// `None` when it is missing or not an index. Every version has written these two lists,
    /// so `{}` is damage, not an empty project.
    fn stored_index_meta(&self) -> Result<Option<IndexMeta>> {
        let path = self.index_meta_path();
        match fs::read(&path) {
            Ok(raw) => {
                let parsed: Option<IndexMeta> = serde_json::from_slice::<serde_json::Value>(&raw)
                    .ok()
                    .filter(|v| ["rules", "sessions"].iter().all(|key| v[key].is_array()))
                    .and_then(|v| serde_json::from_value(v).ok());
                if let Some(mut meta) = parsed {
                    if let Ok((sz, mt)) = crate::segidx::file_stat(&path) {
                        crate::segidx::overlay_pending_sessions(self, &mut meta, sz, mt);
                    }
                    Ok(Some(meta))
                } else {
                    Ok(None)
                }
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(err) => Err(err.into()),
        }
    }

    /// True when `index_meta.json` is large enough to use the O(1) pending session journal
    /// rather than rewriting multi-MiB `INDEX.md` + `index_meta.json` on every session append.
    fn lazy_index_base(&self) -> Option<(u64, u64)> {
        if self.stale_path().try_exists().ok().unwrap_or(true) || !self.index_path().is_file() {
            return None;
        }
        let (sz, mt) = crate::segidx::file_stat(&self.index_meta_path()).ok()?;
        (sz > INDEX_LAZY_BYTES_THRESHOLD).then_some((sz, mt))
    }

    pub fn write_index_and_meta(&self, meta: &IndexMeta) -> Result<()> {
        let mut meta = meta.clone();
        meta.sessions
            .sort_by_cached_key(|s| std::cmp::Reverse((s.event_time(), s.session_id.clone())));
        let meta_json = serde_json::to_string_pretty(&meta)?;
        atomic_write(&self.index_meta_path(), meta_json.as_bytes())?;
        let md = render_index_markdown(&self.project_name, &meta);
        atomic_write(&self.index_path(), md.as_bytes())?;
        #[cfg(test)]
        crate::config::fault::check()?;
        let res = match fs::remove_file(self.stale_path()) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.into()),
            _ => Ok(()),
        };
        if res.is_ok() {
            crate::segidx::clear_pending_sessions(self);
            let _ = crate::segidx::save_rules_snapshot(self, &meta);
        }
        res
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
        let Ok(mut state) = self.load_active_state() else {
            return self.find_or_create_session(host, host_session_id, now, origin, &ActiveSessionsState::default());
        };
        let host_key = format!("{}:{}", host.to_ascii_lowercase(), host_session_id);
        // Moved or deleted by hand while the conversation goes on: look it up again.
        let known = state.by_host_key.get_mut(&host_key).filter(|r| self.root.join(&r.session_rel_path).is_file());
        let rec = if let Some(rec) = known {
            rec.last_activity_at = Utc::now().to_rfc3339();
            rec.clone()
        } else {
            let rec = self.find_or_create_session(host, host_session_id, now, origin, &state)?;
            state.by_host_key.insert(host_key.clone(), rec.clone());
            rec
        };
        state.latest_host_key = Some(host_key);
        let _ = self.save_active_state(&state);
        Ok(rec)
    }

    /// Look up an existing unindexed/orphaned session for `(host, host_session_id)` using O(1)
    /// `segidx` journal lookup first (`BUG-6`), scanning only session files unknown to `segidx`.
    fn find_existing_untracked_session(
        &self,
        host: &str,
        host_session_id: &str,
        state: &ActiveSessionsState,
    ) -> Result<Option<ActiveSessionRecord>> {
        let host_key = format!("{}:{}", host.to_ascii_lowercase(), host_session_id);
        let segidx_lookup =
            crate::segidx::SegIdxEngine::lookup_host_key_and_known_paths(&self.segidx_dir(), &host_key);
        if let Some((Some(rel), _)) = &segidx_lookup {
            let p = self.root.join(rel);
            if p.is_file() {
                if let Ok(session) = read_and_parse_session_light(&p) {
                    if session.host.eq_ignore_ascii_case(host)
                        && session.host_session_id == host_session_id
                    {
                        return Ok(Some(self.active_record(&session, rel.clone())));
                    }
                }
            }
        }
        let known_in_segidx: HashSet<String> =
            segidx_lookup.map(|(_, k)| k).unwrap_or_default();
        let registered: HashSet<_> = state
            .by_host_key
            .values()
            .map(|r| self.root.join(&r.session_rel_path))
            .collect();
        for path in crate::reindex::session_files(self, true)? {
            if registered.contains(&path) {
                continue;
            }
            if let Ok(rel) = path.strip_prefix(&self.root) {
                let rel_norm = rel.to_string_lossy().replace('\\', "/");
                if known_in_segidx.contains(&rel_norm) {
                    continue;
                }
            }
            let Ok(session) = read_and_parse_session_light(&path) else {
                continue;
            };
            if session.host.eq_ignore_ascii_case(host) && session.host_session_id == host_session_id
            {
                let rel = path
                    .strip_prefix(&self.root)?
                    .to_string_lossy()
                    .replace('\\', "/");
                return Ok(Some(self.active_record(&session, rel)));
            }
        }
        Ok(None)
    }

    fn create_session_file(
        &self,
        host: &str,
        host_session_id: &str,
        now: DateTime<Utc>,
        origin: Option<&Worktree>,
        initial_title: Option<String>,
        initial_block: Option<MessageBlock>,
    ) -> Result<ActiveSessionRecord> {
        let month = now.format("%Y-%m").to_string();
        let short_id = &uuid::Uuid::new_v4().simple().to_string()[..6];
        let session_id = format!("{}_{}", now.format("%Y-%m-%d_%H%M%S"), short_id);
        let rel_path = format!("sessions/{}/{}.md", month, session_id);
        let abs_path = self.root.join(&rel_path);
        if let Some(parent) = abs_path.parent() {
            fs::create_dir_all(parent)?;
        }

        let title = initial_title
            .filter(|t| !t.is_empty())
            .unwrap_or_else(|| format!("{} 会话 ({})", host, now.format("%m-%d %H:%M")));
        let blocks = initial_block.into_iter().collect();
        let parsed = ParsedSession {
            session_id,
            host: host.to_string(),
            host_session_id: host_session_id.to_string(),
            started_at: now.to_rfc3339(),
            worktree: origin.map(|w| display_path(&w.top)).unwrap_or_default(),
            branch: origin.and_then(|w| w.head.clone()).unwrap_or_default(),
            title,
            change_lines: Vec::new(),
            blocks,
            original: None,
        };
        let lazy_base = self.lazy_index_base();
        let eager_meta = if lazy_base.is_none() {
            let meta = self.index_for_update();
            let _ = self.mark_index_stale();
            meta.ok()
        } else {
            None
        };
        let rendered = render_session_markdown(&parsed);
        write_session(&abs_path, rendered.as_bytes())?;

        // Post-commit derived metadata updates (best-effort after durable Markdown commit!)
        let mut entry = parsed.index_entry(rel_path.clone());
        entry.recorded_at = Some(Utc::now().to_rfc3339());
        if let Some((sz, mt)) = lazy_base {
            let _ = crate::segidx::append_pending_session(self, sz, mt, &entry);
        } else if let Some(mut meta) = eager_meta {
            meta.sessions.insert(0, entry);
            let _ = self.write_index_and_meta(&meta);
        }
        let _ = crate::segidx::SegIdxEngine::on_session_written(self, &abs_path);
        Ok(self.active_record(&parsed, rel_path))
    }

    fn find_or_create_session(
        &self,
        host: &str,
        host_session_id: &str,
        now: DateTime<Utc>,
        origin: Option<&Worktree>,
        state: &ActiveSessionsState,
    ) -> Result<ActiveSessionRecord> {
        if let Some(found) = self.find_existing_untracked_session(host, host_session_id, state)? {
            return Ok(found);
        }
        self.create_session_file(host, host_session_id, now, origin, None, None)
    }

    fn active_record(&self, parsed: &ParsedSession, rel_path: String) -> ActiveSessionRecord {
        let last = parsed.blocks.iter().rev().find(|b| b.block_id.starts_with('U'));
        ActiveSessionRecord {
            project_id: self.project_id.clone(),
            host: parsed.host.clone(),
            host_session_id: parsed.host_session_id.clone(),
            session_id: parsed.session_id.clone(),
            session_rel_path: rel_path,
            last_round: last.map_or(0, |b| b.round),
            last_user_block_id: last.map(|b| b.block_id.clone()),
            last_user_timestamp: last.map(|b| b.timestamp.clone()),
            last_activity_at: Utc::now().to_rfc3339(),
            transcript_cursor: 0,
            seen_rules: None,
            worktree: (!parsed.worktree.is_empty()).then(|| parsed.worktree.clone()),
        }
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
        self.append_block(host, host_session_id, role, content, timestamp, origin, false)
    }

    /// For a caller that has already ruled out a replay: the same words again were said again.
    pub(crate) fn append_user_words(
        &self,
        host: &str,
        host_session_id: &str,
        content: &str,
        timestamp: DateTime<Utc>,
        origin: Option<&Worktree>,
    ) -> Result<Option<MessageBlock>> {
        self.append_block(host, host_session_id, "user", content, timestamp, origin, true)
    }

    #[allow(clippy::too_many_arguments)]
    fn append_block(
        &self,
        host: &str,
        host_session_id: &str,
        role: &str,
        content: &str,
        timestamp: DateTime<Utc>,
        origin: Option<&Worktree>,
        keep_repeat: bool,
    ) -> Result<Option<MessageBlock>> {
        let trimmed = content.trim();
        if trimmed.is_empty() {
            return Ok(None);
        }
        self.ensure_initialized()?;
        let mut state_opt = self.load_active_state().ok();
        let host_key = format!("{}:{}", host.to_ascii_lowercase(), host_session_id);
        let existing_rec = state_opt
            .as_ref()
            .and_then(|st| st.by_host_key.get(&host_key))
            .filter(|r| self.root.join(&r.session_rel_path).is_file())
            .cloned();

        // Single-write fast path (`BUG-6`): when creating a brand-new session directly from a
        // message, write the session file, index entry, active state, and segidx ONCE (eliminates
        // the double session write + double INDEX.md/index_meta.json rewrite!).
        let mut rec = if let Some(rec) = existing_rec {
            rec
        } else {
            let fallback_state = ActiveSessionsState::default();
            let st_ref = state_opt.as_ref().unwrap_or(&fallback_state);
            if let Some(found) = self.find_existing_untracked_session(host, host_session_id, st_ref)?
            {
                found
            } else {
                let (round, block_id) = if role == "user" {
                    (1, "U1".to_string())
                } else {
                    (1, "A1".to_string())
                };
                let block = MessageBlock {
                    block_id,
                    role: role.to_string(),
                    round,
                    timestamp: timestamp.to_rfc3339(),
                    content: content.to_string(),
                };
                let initial_title = (role == "user")
                    .then(|| derive_auto_title(content, 48))
                    .filter(|t| !t.is_empty());
                let new_rec = self.create_session_file(
                    host,
                    host_session_id,
                    timestamp,
                    origin,
                    initial_title,
                    Some(block.clone()),
                )?;
                if let Some(ref mut st) = state_opt {
                    st.by_host_key.insert(host_key.clone(), new_rec);
                    st.latest_host_key = Some(host_key);
                    let _ = self.save_active_state(st);
                }
                return Ok(Some(block));
            }
        };

        let abs_path = self.root.join(&rec.session_rel_path);
        let mut raw = fs::read_to_string(&abs_path)?;
        let (parsed, _) = parse_session_with_spans_light(&raw);

        // Idempotent dedup: skip if exact same role + content was just recorded.
        if let Some(last) = parsed.blocks.last() {
            if !keep_repeat && last.role == role && last.content.trim() == trimmed {
                return Ok(None);
            }
        }

        if let Some(last) = parsed.blocks.iter().rev().find(|b| b.block_id.starts_with('U')) {
            rec.last_round = rec.last_round.max(last.round);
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
        let header_line_number = raw.matches('\n').count() + 1;
        let block_header = format!("### {} [{}]\n", block.block_id, block.timestamp);
        let raw_body_start = (raw.len() + block_header.len()) as u64;
        write_message_block(&mut raw, &block);
        let raw_body_len = (raw.len() as u64).saturating_sub(raw_body_start) as u32;

        let lazy_base = new_title.as_ref().and_then(|_| self.lazy_index_base());
        let eager_meta = if new_title.is_some() && lazy_base.is_none() {
            let m = self.index_for_update().ok();
            let _ = self.mark_index_stale();
            m
        } else {
            None
        };
        write_session(&abs_path, raw.as_bytes())?;

        // Post-commit derived metadata updates (best-effort after durable Markdown commit!)
        if let Some(title) = &new_title {
            if let Some((sz, mt)) = lazy_base {
                let _ = crate::segidx::append_pending_title(self, sz, mt, &rec.session_id, title);
            } else if let Some(mut meta) = eager_meta {
                if let Some(entry) = meta.sessions.iter_mut().find(|s| s.session_id == rec.session_id)
                {
                    if is_default_session_title(&entry.title) {
                        entry.title = title.clone();
                    }
                }
                let _ = self.write_index_and_meta(&meta);
            }
        }
        let _ = crate::segidx::SegIdxEngine::on_block_appended(
            self,
            &rec.session_id,
            &rec.session_rel_path,
            &block,
            raw_body_start,
            raw_body_len,
            header_line_number as u32,
            new_title.as_deref(),
            &abs_path,
        );

        // Update active state ONCE
        if let Some(mut state) = state_opt.or_else(|| self.load_active_state().ok()) {
            if role == "user" {
                rec.last_round = round;
                rec.last_user_block_id = Some(block_id);
                rec.last_user_timestamp = Some(timestamp.to_rfc3339());
            }
            rec.last_activity_at = Utc::now().to_rfc3339();
            state.by_host_key.insert(host_key.clone(), rec);
            state.latest_host_key = Some(host_key);
            let _ = self.save_active_state(&state);
        }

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
        write_session(&abs_path, raw.as_bytes())
    }

    /// The user message a rule cites as `sessions/….md#U3`.
    pub fn cited_user_block(&self, source_ref: &str) -> Result<MessageBlock> {
        let (path, id) = parse_source_ref(source_ref).ok_or_else(|| anyhow!("无效的会话来源: {source_ref}"))?;
        let session = read_and_parse_session_light(&self.resolve_memory_file(&path)?)?;
        let block = session.blocks.into_iter().find(|b| b.block_id == id)
            .ok_or_else(|| anyhow!("来源块不存在: {source_ref}"))?;
        if block.role != "user" {
            return Err(anyhow!("来源必须是用户块: {source_ref}"));
        }
        Ok(block)
    }

    /// Resolve a safe relative memory path without `2N` `canonicalize()` syscalls (`BUG-5`),
    /// preserving full path-traversal and symlink-escape protection.
    pub(crate) fn resolve_memory_file(&self, relative: &str) -> Result<PathBuf> {
        if !is_safe_relative_path(relative) {
            return Err(anyhow!("无效的记忆路径: {relative}"));
        }
        let root = self.canonical_root()?;
        let base = match relative.split_once('/') {
            Some(("sessions", _)) => root.join("sessions"),
            None if relative == "INDEX.md" => root.clone(),
            _ => return Err(anyhow!("无效的记忆路径: {relative}")),
        };
        // Build path component-by-component so native Windows separators are used with `\\?\` root.
        let mut path = root.clone();
        for part in relative.split('/') {
            path.push(part);
        }
        if let Ok(meta) = fs::symlink_metadata(&path) {
            if !meta.file_type().is_symlink() && meta.is_file() {
                if let Some(parent) = path.parent() {
                    let parent_ok = self
                        .safe_dirs
                        .read()
                        .is_ok_and(|s| s.contains(parent))
                        || parent.canonicalize().is_ok_and(|cp| {
                            let ok = cp == parent && (cp == base || cp.starts_with(&base));
                            if ok {
                                if let Ok(mut s) = self.safe_dirs.write() {
                                    s.insert(cp);
                                }
                            }
                            ok
                        });
                    if parent_ok {
                        return Ok(path);
                    }
                }
            }
            let canon = path
                .canonicalize()
                .with_context(|| format!("记忆文件不存在: {relative}"))?;
            if !canon.starts_with(&base) || !canon.is_file() {
                return Err(anyhow!("无效的记忆文件: {relative}"));
            }
            return Ok(canon);
        }
        // Moved in an editor: older references still name the previous folder.
        let mut candidate = self.root.join(relative);
        let mut files = crate::reindex::session_files(self, true)?;
        files.retain(|p| p.file_name() == candidate.file_name());
        if files.len() == 1 {
            candidate = files.remove(0);
        }
        let canon = candidate
            .canonicalize()
            .with_context(|| format!("记忆文件不存在: {relative}"))?;
        if !canon.starts_with(&base) || !canon.is_file() {
            return Err(anyhow!("无效的记忆文件: {relative}"));
        }
        Ok(canon)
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
    /// What a rebuild could not read. Rules it may have changed are not certain to be current.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub damaged: Vec<Damage>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Damage {
    /// Relative to the project's memory directory.
    pub file: String,
    /// Rules named in the unreadable decision, as far as can be told.
    #[serde(default)]
    pub rules: Vec<String>,
    /// The whole file is unusable, not one decision line in it.
    #[serde(default)]
    pub whole_file: bool,
}

impl IndexMeta {
    pub fn is_doubtful(&self, rule_id: &str) -> bool {
        self.damaged.iter().any(|d| d.rules.iter().any(|id| id == rule_id))
    }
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
                "- **{} v{}** [{} · {scope}{}] {} `[来源: {} | 更新: {}]`\n",
                r.id, r.version, r.level.label(), r.repeat_note(), r.text, r.source_ref, r.updated_at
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

pub(crate) fn unescape_body_pub(body: &str) -> String {
    unescape_body(body)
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
        if parse_session_with_spans(raw).0 == *session {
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

/// Read and parse a session without cloning `original` (`BUG-7`), for read-only consumers.
pub(crate) fn read_and_parse_session_light(path: &Path) -> Result<ParsedSession> {
    let raw = fs::read_to_string(path)
        .with_context(|| format!("读取会话文档失败: {}", path.display()))?;
    Ok(parse_session_with_spans_light(&raw).0)
}

pub fn parse_session_markdown(raw: &str) -> Result<ParsedSession> {
    Ok(parse_session_with_spans(raw).0)
}

pub(crate) fn parse_session_with_spans(raw: &str) -> (ParsedSession, Vec<BlockSpan<'_>>) {
    parse_session_with_spans_impl(raw, true)
}

/// Zero-clone session parser skipping `original: Some(raw.to_string())` when not editing (`BUG-7`).
pub(crate) fn parse_session_with_spans_light(raw: &str) -> (ParsedSession, Vec<BlockSpan<'_>>) {
    parse_session_with_spans_impl(raw, false)
}

fn parse_session_with_spans_impl(raw: &str, keep_original: bool) -> (ParsedSession, Vec<BlockSpan<'_>>) {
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
        .iter()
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
                round: parse_round_from_block_id(span.id),
                block_id: span.id.to_string(),
                timestamp: span.timestamp.to_string(),
                role: role.to_string(),
                content,
            }
        })
        .collect();

    let parsed = ParsedSession {
        session_id,
        host,
        host_session_id,
        started_at,
        worktree,
        branch,
        title,
        change_lines,
        blocks,
        original: keep_original.then(|| raw.to_string()),
    };
    (parsed, layout)
}

pub(crate) struct BlockSpan<'a> {
    id: &'a str,
    timestamp: &'a str,
    pub header: usize,
    pub body: usize,
    pub end: usize,
    pub line: usize,
}

fn transcript_layout(raw: &str) -> (Option<usize>, Vec<BlockSpan<'_>>) {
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

fn parse_block_header(rest: &str) -> Option<(&str, &str)> {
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
    .then_some((id, timestamp))
}

fn is_block_id(id: &str) -> bool {
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    // `A3-2`: second reply of round 3. `U3-2`: a user message put back after round 3 began.
    id.strip_prefix(['U', 'A'])
        .is_some_and(|n| n.split_once('-').map_or_else(|| digits(n), |(a, b)| digits(a) && digits(b)))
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

    #[test]
    fn session_sync_precedes_replace_but_index_skips_sync() {
        use crate::config::fault;
        let dir = tempfile::tempdir().unwrap();
        let store = ProjectStore::new(dir.path(), "demo", "Demo");
        let rec = store.get_or_create_session("pi", "a", Utc::now()).unwrap();
        let path = store.root.join(&rec.session_rel_path);
        let before = fs::read(&path).unwrap();
        fault::fail_after(Some(1));
        assert!(store.append_session_records(&rec.session_rel_path, "- test").is_err());
        assert_eq!(fs::read(path).unwrap(), before);
        fault::fail_after(Some(1));
        atomic_write(&store.index_path(), b"index").unwrap();
        fault::fail_after(None);
    }

    #[test]
    fn legacy_active_state_with_removed_fields_still_loads() {
        let tmp = tempfile::tempdir().unwrap();
        let store = ProjectStore::new(tmp.path(), "demo", "Demo");
        let rec = store.get_or_create_session("pi", "legacy", Utc::now()).unwrap();
        let mut legacy = serde_json::to_value(rec).unwrap();
        legacy["pushed_blocks"] = serde_json::json!(["prior#U3"]);
        legacy["startup_delivered"] = serde_json::json!(true);
        let rec: ActiveSessionRecord = serde_json::from_value(legacy).unwrap();
        assert_eq!(rec.seen_rules, None);
        assert!(serde_json::to_value(rec).unwrap().get("startup_delivered").is_none());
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
