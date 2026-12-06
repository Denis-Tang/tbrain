use crate::config::atomic_write;
use anyhow::{anyhow, Context, Result};
use chrono::{DateTime, Utc};
use fs2::FileExt;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, HashMap};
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

#[derive(Debug, Clone, Serialize, Deserialize)]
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
    #[serde(default)]
    pub note: Option<String>,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LongTermRule {
    pub id: String,
    pub text: String,
    pub source_ref: String,
    pub updated_at: String,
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

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ParsedSession {
    pub session_id: String,
    pub host: String,
    pub host_session_id: String,
    pub started_at: String,
    pub title: String,
    pub change_lines: Vec<String>,
    pub blocks: Vec<MessageBlock>,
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
            let meta = IndexMeta::default();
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
        let meta_json = serde_json::to_string_pretty(meta)?;
        atomic_write(&self.index_meta_path(), meta_json.as_bytes())?;
        let md = render_index_markdown(&self.project_name, meta);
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

    pub fn get_or_create_session(
        &self,
        host: &str,
        host_session_id: &str,
        now: DateTime<Utc>,
    ) -> Result<ActiveSessionRecord> {
        self.ensure_initialized()?;
        let mut state = self.load_active_state()?;
        let host_key = format!("{}:{}", host.to_ascii_lowercase(), host_session_id);
        if let Some(rec) = state.by_host_key.get_mut(&host_key) {
            rec.last_activity_at = now.to_rfc3339();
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
            title: format!("{} 会话 ({})", host, now.format("%m-%d %H:%M")),
            change_lines: Vec::new(),
            blocks: Vec::new(),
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
            last_activity_at: now.to_rfc3339(),
            transcript_cursor: 0,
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
        let trimmed = content.trim();
        if trimmed.is_empty() {
            return Ok(None);
        }
        let mut rec = self.get_or_create_session(host, host_session_id, timestamp)?;
        let abs_path = self.root.join(&rec.session_rel_path);
        let mut parsed = read_and_parse_session(&abs_path)?;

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
            content: trimmed.to_string(),
        };
        parsed.blocks.push(block.clone());
        atomic_write(&abs_path, render_session_markdown(&parsed).as_bytes())?;

        // Update active state
        let mut state = self.load_active_state()?;
        let host_key = format!("{}:{}", host.to_ascii_lowercase(), host_session_id);
        if role == "user" {
            rec.last_round = round;
            rec.last_user_block_id = Some(block_id);
            rec.last_user_timestamp = Some(timestamp.to_rfc3339());
        }
        rec.last_activity_at = timestamp.to_rfc3339();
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
        let abs_path = self.root.join(session_rel_path);
        let mut parsed = read_and_parse_session(&abs_path)?;
        let mut line = format!(
            "- [PENDING | {} | {} | id:{}] 第 {} 轮 ({})",
            change.kind.label(),
            change.user_timestamp,
            change.id,
            change.round,
            change.block_id
        );
        if let Some(target) = &change.target_rule {
            if !target.trim().is_empty() {
                line.push_str(&format!(" | 目标: {}", target.trim()));
            }
        }
        if let Some(note) = &change.note {
            if !note.trim().is_empty() {
                line.push_str(&format!(" | 备注: {}", note.trim()));
            }
        }
        parsed.change_lines.push(line);
        atomic_write(&abs_path, render_session_markdown(&parsed).as_bytes())?;
        Ok(())
    }

    pub fn protected_blocks_for_session(&self, session_id: &str) -> Result<BTreeSet<String>> {
        let mut protected = BTreeSet::new();
        // 1. Referenced by any long-term rule in INDEX.md
        let meta = self.load_index_meta()?;
        for rule in &meta.rules {
            if rule.source_ref.contains(session_id) {
                if let Some((_, frag)) = rule.source_ref.split_once('#') {
                    let bid = frag.split_whitespace().next().unwrap_or(frag).trim();
                    if !bid.is_empty() {
                        protected.insert(bid.to_string());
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
        if let Some(entry) = meta.sessions.iter().find(|s| s.session_id == session_id) {
            let abs = self.root.join(&entry.raw_rel_path);
            if abs.exists() {
                let parsed = read_and_parse_session(&abs)?;
                for line in &parsed.change_lines {
                    if let Some(start) = line.find('(') {
                        if let Some(end) = line[start + 1..].find(')') {
                            let bid = line[start + 1..start + 1 + end].trim();
                            if bid.starts_with('U') || bid.starts_with('A') {
                                protected.insert(bid.to_string());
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

        let raw_abs = self.root.join(&entry.raw_rel_path);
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
            let Some(&s_idx) = id_to_idx.get(r.start_block.as_str()) else {
                continue;
            };
            let Some(&e_idx) = id_to_idx.get(r.end_block.as_str()) else {
                continue;
            };
            let (lo, hi) = if s_idx <= e_idx {
                (s_idx, e_idx)
            } else {
                (e_idx, s_idx)
            };
            for idx in lo..=hi {
                let bid = &parsed.blocks[idx].block_id;
                if protected.contains(bid) {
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
                out.push_str(&format!("### {} [{}]\n{}\n\n", b.block_id, b.timestamp, b.content));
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

        let pruned_rel = entry.raw_rel_path.replacen("sessions/", "pruned/", 1);
        let pruned_abs = self.root.join(&pruned_rel);
        atomic_write(&pruned_abs, out.as_bytes())?;

        // Update index metadata with pruned path
        if let Some(item) = meta.sessions.iter_mut().find(|s| s.session_id == session_id) {
            item.pruned_rel_path = Some(pruned_rel.clone());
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
            match &s.pruned_rel_path {
                Some(pruned) => out.push_str(&format!(
                    "- {} | [{}] {} | [精简版]({}) | [原话]({})\n",
                    s.date, s.host, s.title, pruned, s.raw_rel_path
                )),
                None => out.push_str(&format!(
                    "- {} | [{}] {} | [原话]({})\n",
                    s.date, s.host, s.title, s.raw_rel_path
                )),
            }
        }
    }
    out
}

pub fn render_session_markdown(session: &ParsedSession) -> String {
    let mut out = String::new();
    out.push_str(&format!("# {}\n\n", session.title));
    out.push_str(&format!(
        "- session_id: `{}`\n- host: `{}`\n- host_session_id: `{}`\n- started_at: `{}`\n\n",
        session.session_id, session.host, session.host_session_id, session.started_at
    ));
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
        out.push_str(&format!("### {} [{}]\n{}\n\n", b.block_id, b.timestamp, b.content));
    }
    out
}

pub fn read_and_parse_session(path: &Path) -> Result<ParsedSession> {
    let raw = fs::read_to_string(path)
        .with_context(|| format!("读取会话文档失败: {}", path.display()))?;
    parse_session_markdown(&raw)
}

pub fn parse_session_markdown(raw: &str) -> Result<ParsedSession> {
    let mut title = String::new();
    let mut session_id = String::new();
    let mut host = String::new();
    let mut host_session_id = String::new();
    let mut started_at = String::new();
    let mut change_lines = Vec::new();
    let mut blocks = Vec::new();

    enum Section {
        Header,
        Changes,
        Transcript,
    }
    let mut section = Section::Header;
    let mut cur_block: Option<MessageBlock> = None;

    for line in raw.lines() {
        if line.starts_with("# ") && title.is_empty() {
            title = line[2..].trim().to_string();
            continue;
        }
        if line.trim() == "## 变更区" {
            section = Section::Changes;
            continue;
        }
        if line.trim() == "## 会话原话" {
            section = Section::Transcript;
            continue;
        }

        match section {
            Section::Header => {
                if let Some(val) = extract_meta(line, "session_id") {
                    session_id = val;
                } else if let Some(val) = extract_meta(line, "host") {
                    host = val;
                } else if let Some(val) = extract_meta(line, "host_session_id") {
                    host_session_id = val;
                } else if let Some(val) = extract_meta(line, "started_at") {
                    started_at = val;
                }
            }
            Section::Changes => {
                let t = line.trim();
                if t.starts_with("- ") {
                    change_lines.push(t.to_string());
                }
            }
            Section::Transcript => {
                if let Some(rest) = line.strip_prefix("### ") {
                    if let Some(mut b) = cur_block.take() {
                        b.content = b.content.trim().to_string();
                        blocks.push(b);
                    }
                    if let Some((bid, ts)) = parse_block_header(rest) {
                        let role = if bid.starts_with('U') {
                            "user"
                        } else {
                            "assistant"
                        };
                        let round = parse_round_from_block_id(&bid);
                        cur_block = Some(MessageBlock {
                            block_id: bid,
                            role: role.to_string(),
                            round,
                            timestamp: ts,
                            content: String::new(),
                        });
                    }
                } else if let Some(b) = cur_block.as_mut() {
                    if !b.content.is_empty() {
                        b.content.push('\n');
                    }
                    b.content.push_str(line);
                }
            }
        }
    }
    if let Some(mut b) = cur_block.take() {
        b.content = b.content.trim().to_string();
        blocks.push(b);
    }

    Ok(ParsedSession {
        session_id,
        host,
        host_session_id,
        started_at,
        title,
        change_lines,
        blocks,
    })
}

fn extract_meta(line: &str, key: &str) -> Option<String> {
    let prefix = format!("- {}: ", key);
    let rest = line.trim().strip_prefix(&prefix)?;
    Some(rest.trim().trim_matches('`').to_string())
}

fn parse_block_header(rest: &str) -> Option<(String, String)> {
    let lb = rest.find('[')?;
    let rb = rest[lb + 1..].find(']')?;
    let bid = rest[..lb].trim().to_string();
    let ts = rest[lb + 1..lb + 1 + rb].trim().to_string();
    if bid.is_empty() {
        None
    } else {
        Some((bid, ts))
    }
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
    fn deterministic_prune_protects_referenced_blocks_and_keeps_raw_intact() {
        let tmp = tempfile::tempdir().unwrap();
        let store = ProjectStore::new(tmp.path(), "demo", "Demo");
        let t1 = Utc.with_ymd_and_hms(2026, 12, 6, 10, 0, 0).unwrap();
        let t2 = Utc.with_ymd_and_hms(2026, 12, 6, 10, 1, 0).unwrap();
        let t3 = Utc.with_ymd_and_hms(2026, 12, 6, 10, 2, 0).unwrap();

        store.append_message("antigravity", "conv-1", "user", "第一轮重要需求", t1).unwrap();
        store.append_message("antigravity", "conv-1", "assistant", "第一轮回复", t1).unwrap();
        store.append_message("antigravity", "conv-1", "user", "第二轮报错试错", t2).unwrap();
        store.append_message("antigravity", "conv-1", "assistant", "第二轮试错回复", t2).unwrap();
        store.append_message("antigravity", "conv-1", "user", "第三轮最终定稿规则", t3).unwrap();

        let state = store.load_active_state().unwrap();
        let rec = state.by_host_key.get("antigravity:conv-1").unwrap();

        // Mark U3 as protected via INDEX rule
        let mut meta = store.load_index_meta().unwrap();
        meta.rules.push(LongTermRule {
            id: "R001".into(),
            text: "最终定稿规则".into(),
            source_ref: format!("{}#U3", rec.session_rel_path),
            updated_at: t3.to_rfc3339(),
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

        assert_eq!(res.removed_blocks, 3); // A1, U2, A2
        assert_eq!(res.skipped_protected, vec!["U3".to_string()]);

        let pruned_text = fs::read_to_string(store.root.join(&res.pruned_rel_path)).unwrap();
        assert!(pruned_text.contains("第一轮重要需求"));
        assert!(pruned_text.contains("> [已省略：A1 ~ A2（共 3 段），接续自 U1]"));
        assert!(pruned_text.contains("第三轮最终定稿规则"));
        assert!(!pruned_text.contains("第二轮报错试错"));

        // Raw file must remain 100% untouched!
        let raw_text = fs::read_to_string(store.root.join(&rec.session_rel_path)).unwrap();
        assert!(raw_text.contains("第二轮报错试错"));
    }
}
