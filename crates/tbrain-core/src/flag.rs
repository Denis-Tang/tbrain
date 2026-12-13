//! Locating the evidence for `tbrain flag`: the flagging session and one of its user blocks.
use crate::storage::{ActiveSessionRecord, MessageBlock, ProjectStore};
use anyhow::{anyhow, Result};

/// Finds the session recorded for `host_key`.
/// Never substitutes another session: a wrong source is worse than no record.
pub(crate) fn resolve_session(store: &ProjectStore, host_key: &str) -> Result<ActiveSessionRecord> {
    // Hooks store the host part lower-cased; the session id part is kept verbatim.
    let host_key = match host_key.split_once(':') {
        Some((host, id)) => format!("{}:{id}", host.to_ascii_lowercase()),
        None => host_key.to_string(),
    };
    store.load_active_state()?.by_host_key.remove(&host_key).ok_or_else(|| {
        anyhow!("项目 {} 没有会话 {host_key}，请使用本会话 Tbrain 提示里给出的 --host-key", store.project_name)
    })
}

/// One user block of `rec`'s session, the latest by default.
pub(crate) fn session_user_block(
    store: &ProjectStore,
    rec: &ActiveSessionRecord,
    block_id: Option<&str>,
) -> Result<MessageBlock> {
    let block_id = match block_id {
        Some(id) => id.trim().to_string(),
        None => rec
            .last_user_block_id
            .clone()
            .ok_or_else(|| anyhow!("会话 {}:{} 还没有用户消息", rec.host, rec.host_session_id))?,
    };
    let source = format!("{}#{block_id}", rec.session_rel_path.replace('\\', "/"));
    let (_, mut blocks) = store
        .validated_source_blocks(&source, true)
        .map_err(|err| anyhow!(err))?;
    blocks.pop().ok_or_else(|| anyhow!("来源块不存在: {source}"))
}
