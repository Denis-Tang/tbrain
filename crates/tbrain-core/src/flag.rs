use crate::config::TbrainConfig;
use crate::storage::{
    collapse_whitespace, parse_flexible_timestamp, ChangeKind, PendingChange, ProjectStore,
};
use anyhow::{anyhow, Result};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

#[derive(Debug, Clone)]
pub struct FlagRequest {
    pub project_id: String,
    pub kind: ChangeKind,
    pub host_key: Option<String>,
    pub round_override: Option<u32>,
    pub target_rule: Option<String>,
    pub supersedes: Option<String>,
    pub note: Option<String>,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FlagStatus {
    #[default]
    Current,
    Superseded,
}

#[derive(Debug, Default, Clone, Copy)]
pub struct PendingStatus<'a> {
    pub status: FlagStatus,
    pub superseded_by: Option<&'a str>,
    pub superseded_at: Option<&'a str>,
    pub in_chain: bool,
}

/// Returns statuses in input order. Explicit links take priority over inferred
/// links. A fork follows the newest successor. Paths without a terminal stay unlabelled.
pub fn pending_statuses(pending: &[PendingChange]) -> Vec<PendingStatus<'_>> {
    let times: Vec<_> = pending
        .iter()
        .map(|p| parse_flexible_timestamp(&p.user_timestamp))
        .collect();
    let compare_time = |a: usize, b: usize| match (times[a], times[b]) {
        (Some(a), Some(b)) => a.cmp(&b),
        _ => pending[a].user_timestamp.cmp(&pending[b].user_timestamp),
    };
    let compare = |a: usize, b: usize| {
        compare_time(a, b)
            .then_with(|| pending[a].created_at.cmp(&pending[b].created_at))
            .then_with(|| pending[a].id.cmp(&pending[b].id))
    };
    let mut explicit = HashMap::new();
    let mut by_rule = HashMap::new();
    for (i, change) in pending.iter().enumerate() {
        if let Some(id) = change.supersedes.as_deref() {
            let next = explicit.entry(id).or_insert(i);
            if compare(i, *next).is_gt() {
                *next = i;
            }
        }
        if matches!(change.kind, ChangeKind::Conflict | ChangeKind::Revoke) {
            if let Some(rule) = change.target_rule.as_deref() {
                let next = by_rule.entry(rule).or_insert(i);
                if compare(i, *next).is_gt() {
                    *next = i;
                }
            }
        }
    }
    let next: Vec<_> = pending
        .iter()
        .enumerate()
        .map(|(i, change)| {
            explicit.get(change.id.as_str()).copied().or_else(|| {
                change
                    .target_rule
                    .as_deref()
                    .and_then(|rule| by_rule.get(rule).copied())
                    .filter(|&j| compare_time(j, i).is_gt())
            })
        })
        .collect();

    let mut visited = vec![false; pending.len()];
    let mut tails = vec![None; pending.len()];
    for start in 0..pending.len() {
        let mut path = Vec::new();
        let mut i = start;
        let tail = loop {
            if visited[i] {
                break tails[i];
            }
            visited[i] = true;
            path.push(i);
            match next[i] {
                Some(j) => i = j,
                None => break Some(i),
            }
        };
        for i in path {
            tails[i] = tail;
        }
    }
    let mut statuses = vec![PendingStatus::default(); pending.len()];
    for (i, tail) in tails.into_iter().enumerate() {
        if let Some(tail) = tail.filter(|&tail| tail != i) {
            statuses[i] = PendingStatus {
                status: FlagStatus::Superseded,
                superseded_by: Some(&pending[tail].id),
                superseded_at: Some(&pending[tail].user_timestamp),
                in_chain: true,
            };
            statuses[tail].in_chain = true;
        }
    }
    statuses
}

impl PendingChange {
    pub(crate) fn source_ref(&self) -> String {
        format!(
            "{}#{}",
            self.session_rel_path.replace('\\', "/"),
            self.block_id
        )
    }

    pub(crate) fn user_text(&self, store: &ProjectStore) -> Option<String> {
        let (_, blocks) = store
            .validated_source_blocks(&self.source_ref(), true)
            .ok()?;
        Some(blocks.into_iter().last()?.content)
    }
}

pub(crate) fn pending_quote(text: &str, limit: usize) -> String {
    collapse_whitespace(text).chars().take(limit).collect()
}

/// Deterministic change flagging: resolves active session & real latest user round/timestamp
/// automatically so the LLM never has to guess session IDs or count turns.
/// Immediately persists into both the session's `## 变更区` and `pending.json` (newest-first).
pub fn record_flag(cfg: &TbrainConfig, req: FlagRequest) -> Result<PendingChange> {
    let proj = cfg
        .projects
        .iter()
        .find(|p| p.id == req.project_id || p.name.eq_ignore_ascii_case(&req.project_id))
        .ok_or_else(|| anyhow!("未找到项目: {}", req.project_id))?;

    let store = ProjectStore::new(&cfg.memory_root, &proj.id, &proj.name);
    let _guard = store.lock()?;
    store.ensure_initialized()?;
    let mut pending = store.load_pending()?;
    if let Some(id) = &req.supersedes {
        if !id.starts_with("chg_") || !pending.iter().any(|p| p.id == *id) {
            return Err(anyhow!("当前待合并变更中找不到要取代的 ID: {id}"));
        }
    }

    let state = store.load_active_state()?;
    let rec = req
        .host_key
        .as_deref()
        .and_then(|k| state.by_host_key.get(k))
        .or_else(|| {
            state
                .latest_host_key
                .as_deref()
                .and_then(|k| state.by_host_key.get(k))
        })
        .ok_or_else(|| anyhow!("项目 {} 当前没有活跃会话可打标", proj.name))?;

    let round = req.round_override.unwrap_or_else(|| rec.last_round.max(1));
    let block_id = if req.round_override.is_some() {
        format!("U{}", round)
    } else {
        rec.last_user_block_id
            .clone()
            .unwrap_or_else(|| format!("U{}", round))
    };

    let now = Utc::now().to_rfc3339();
    let user_timestamp = rec
        .last_user_timestamp
        .clone()
        .unwrap_or_else(|| now.clone());

    let change = PendingChange {
        id: format!("chg_{}", &uuid::Uuid::new_v4().simple().to_string()[..8]),
        kind: req.kind,
        session_id: rec.session_id.clone(),
        session_rel_path: rec.session_rel_path.clone(),
        block_id,
        round,
        user_timestamp,
        target_rule: req.target_rule,
        supersedes: req.supersedes,
        note: req.note,
        created_at: now,
    };

    // 1. Append pointer line into session's `## 变更区`
    store.append_change_line_to_session(&rec.session_rel_path, &change)?;

    // 2. Persist into `pending.json` sorted newest user_timestamp first
    pending.push(change.clone());
    store.save_pending(&mut pending)?;

    Ok(change)
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn change(id: &str, day: u32, kind: ChangeKind) -> PendingChange {
        let timestamp = format!("2026-03-{day:02}T12:00:00Z");
        PendingChange {
            id: id.into(),
            kind,
            session_id: "session".into(),
            session_rel_path: "sessions/test.md".into(),
            block_id: "U1".into(),
            round: 1,
            user_timestamp: timestamp.clone(),
            target_rule: None,
            supersedes: None,
            note: None,
            created_at: timestamp,
        }
    }

    #[test]
    fn change_line_round_trips_and_reads_legacy_notes() {
        use crate::storage::{parse_change_line, read_and_parse_session};
        let old = "- [PENDING | CONFLICT | 2026-03-14T12:00:00Z | id:chg_a] 第 1 轮 (U1) | 目标: R1 | 备注: 旧 | 备注: a";
        let mut change = parse_change_line(old, "session", "sessions/test.md").unwrap();
        assert_eq!(change.created_at, change.user_timestamp);
        assert_eq!(change.note.as_deref(), Some("旧 | 备注: a"));
        assert_eq!(change.target_rule.as_deref(), Some("R1"));
        assert_eq!(change.supersedes, None);

        let tmp = tempfile::tempdir().unwrap();
        let store = ProjectStore::new(tmp.path(), "test", "Test");
        let rec = store.get_or_create_session("host", "id", Utc::now()).unwrap();
        change.session_id = rec.session_id;
        change.session_rel_path = rec.session_rel_path;
        change.note = Some(" 第一行\n第二行 | 取代: chg_fake".into());
        change.supersedes = Some("chg_prev".into());
        change.created_at = Utc::now().to_rfc3339();
        let path = &change.session_rel_path;
        store.append_change_line_to_session(path, &change).unwrap();
        let session = read_and_parse_session(&store.root.join(path)).unwrap();
        assert_eq!(session.change_lines.len(), 1);
        let line = &session.change_lines[0];
        assert!(line.ends_with(" | 取代: chg_prev"));
        assert_eq!(parse_change_line(line, &session.session_id, path).unwrap(), change);
    }

    #[test]
    fn explicit_chain_resolves_to_terminal_and_leaves_unrelated_unlabelled() {
        let first = change("chg_a", 14, ChangeKind::NewRule);
        let mut second = change("chg_b", 17, ChangeKind::Conflict);
        let mut last = change("chg_c", 20, ChangeKind::Conflict);
        second.supersedes = Some(first.id.clone());
        last.supersedes = Some(second.id.clone());
        let unrelated = change("chg_d", 21, ChangeKind::NewRule);
        let pending = [second, unrelated, last, first];
        let statuses = pending_statuses(&pending);
        for i in [0, 3] {
            assert_eq!(statuses[i].status, FlagStatus::Superseded);
            assert_eq!(statuses[i].superseded_by, Some("chg_c"));
            assert_eq!(statuses[i].superseded_at, Some("2026-03-20T12:00:00Z"));
            assert!(statuses[i].in_chain);
        }
        assert_eq!(statuses[2].status, FlagStatus::Current);
        assert!(statuses[2].in_chain);
        assert_eq!(statuses[1].status, FlagStatus::Current);
        assert!(!statuses[1].in_chain);
    }

    #[test]
    fn same_target_supersession_requires_a_newer_conflict_or_revoke() {
        let mut pending = [
            change("chg_a", 14, ChangeKind::Conflict),
            change("chg_b", 17, ChangeKind::Conflict),
            change("chg_c", 20, ChangeKind::Revoke),
            change("chg_d", 21, ChangeKind::NewRule),
            change("chg_e", 20, ChangeKind::Conflict),
        ];
        for change in &mut pending {
            change.target_rule = Some("R1".into());
        }
        pending[4].user_timestamp = "2026-03-20T13:00:00+01:00".into();
        let statuses = pending_statuses(&pending);
        assert_eq!(statuses[0].superseded_by, Some("chg_e"));
        assert_eq!(statuses[1].superseded_by, statuses[0].superseded_by);
        assert_eq!(statuses[2].status, FlagStatus::Current);
        assert_eq!(statuses[4].status, FlagStatus::Current);
        assert!(!statuses[3].in_chain);
    }

    #[test]
    fn cycles_and_paths_into_them_have_no_terminal_label() {
        let mut a = change("chg_a", 14, ChangeKind::NewRule);
        let mut b = change("chg_b", 17, ChangeKind::Conflict);
        let mut feeder = change("chg_feeder", 12, ChangeKind::NewRule);
        let mut self_link = change("chg_self", 20, ChangeKind::Revoke);
        a.supersedes = Some(b.id.clone());
        b.supersedes = Some(a.id.clone());
        b.target_rule = Some("R1".into());
        feeder.target_rule = b.target_rule.clone();
        self_link.supersedes = Some(self_link.id.clone());
        let pending = [a, b, feeder, self_link];
        assert!(pending_statuses(&pending).iter().all(|status| {
            status.status == FlagStatus::Current
                && !status.in_chain
                && status.superseded_by.is_none()
        }));
    }

    #[test]
    fn legacy_pending_preserves_its_shape_and_unknown_supersedes_is_rejected() {
        let tmp = tempfile::tempdir().unwrap();
        let mut cfg = TbrainConfig::default();
        cfg.memory_root = tmp.path().to_path_buf();
        let project = cfg.upsert_project("Demo".into(), vec![]);
        let store = ProjectStore::new(&cfg.memory_root, &project.id, &project.name);
        store.ensure_initialized().unwrap();
        let original = serde_json::to_value(change("chg_old", 14, ChangeKind::NewRule)).unwrap();
        assert!(original.get("supersedes").is_none());
        std::fs::write(
            store.pending_path(),
            serde_json::json!([original]).to_string(),
        )
        .unwrap();
        let mut pending = store.load_pending().unwrap();
        assert!(pending[0].supersedes.is_none());
        store.save_pending(&mut pending).unwrap();
        let roundtrip: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(store.pending_path()).unwrap()).unwrap();
        assert_eq!(roundtrip, serde_json::json!([original]));

        let error = record_flag(
            &cfg,
            FlagRequest {
                project_id: project.id,
                kind: ChangeKind::Revoke,
                host_key: None,
                round_override: None,
                target_rule: None,
                supersedes: Some("chg_missing".into()),
                note: None,
            },
        )
        .unwrap_err();
        assert!(error.to_string().contains("找不到要取代的 ID"));
        assert_eq!(store.load_pending().unwrap().len(), 1);
    }

    #[test]
    fn flag_immediately_surfaces_newest_first_for_next_session() {
        let tmp = tempfile::tempdir().unwrap();
        let mut cfg = TbrainConfig::default();
        cfg.memory_root = tmp.path().to_path_buf();
        let proj = cfg.upsert_project("Demo".into(), vec![r"D:\Demo".into()]);
        let store = ProjectStore::new(&cfg.memory_root, &proj.id, &proj.name);

        let t1 = Utc.with_ymd_and_hms(2026, 12, 6, 8, 0, 0).unwrap();
        let t2 = Utc.with_ymd_and_hms(2026, 12, 6, 9, 0, 0).unwrap();

        store
            .append_message("antigravity", "s1", "user", "旧决定：超时 5 分钟", t1)
            .unwrap();
        let c1 = record_flag(
            &cfg,
            FlagRequest {
                project_id: proj.id.clone(),
                kind: ChangeKind::NewRule,
                host_key: Some("antigravity:s1".into()),
                round_override: None,
                target_rule: None,
                supersedes: None,
                note: Some("超时 5 分钟".into()),
            },
        )
        .unwrap();

        store
            .append_message("codex", "s2", "user", "新决定：放宽到 10 分钟", t2)
            .unwrap();
        let c2 = record_flag(
            &cfg,
            FlagRequest {
                project_id: proj.id.clone(),
                kind: ChangeKind::Conflict,
                host_key: Some("codex:s2".into()),
                round_override: None,
                target_rule: Some("R001".into()),
                supersedes: None,
                note: Some("放宽到 10 分钟".into()),
            },
        )
        .unwrap();

        let pending = store.load_pending().unwrap();
        assert_eq!(pending.len(), 2);
        // Newest user_timestamp MUST be first!
        assert_eq!(pending[0].id, c2.id);
        assert_eq!(pending[1].id, c1.id);
    }
}
