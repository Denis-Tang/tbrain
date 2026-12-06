use crate::config::TbrainConfig;
use crate::storage::{ChangeKind, PendingChange, ProjectStore};
use anyhow::{anyhow, Result};
use chrono::Utc;

#[derive(Debug, Clone)]
pub struct FlagRequest {
    pub project_id: String,
    pub kind: ChangeKind,
    pub host_key: Option<String>,
    pub round_override: Option<u32>,
    pub target_rule: Option<String>,
    pub note: Option<String>,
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
        note: req.note,
        created_at: now,
    };

    // 1. Append pointer line into session's `## 变更区`
    store.append_change_line_to_session(&rec.session_rel_path, &change)?;

    // 2. Persist into `pending.json` sorted newest user_timestamp first
    let mut pending = store.load_pending()?;
    pending.push(change.clone());
    store.save_pending(&mut pending)?;

    Ok(change)
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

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
