//! Locating the evidence for `tbrain flag`: the flagging session and one of its user blocks.
use crate::storage::{collapse_whitespace, read_and_parse_session, ActiveSessionRecord, MessageBlock, ProjectStore};
use anyhow::{anyhow, bail, Result};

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

/// The user message of `rec`'s session that holds `quote`, the latest one when several do.
/// The program finds it, so the agent never has to know a block number. `block` pins one.
pub(crate) fn quoted_user_block(
    store: &ProjectStore,
    rec: &ActiveSessionRecord,
    quote: &str,
    block: Option<&str>,
) -> Result<MessageBlock> {
    let relative = rec.session_rel_path.replace('\\', "/");
    if let Some(id) = block.map(str::trim) {
        store.validate_source_ref(&format!("{relative}#{id}"), true).map_err(|err| anyhow!(err))?;
    }
    let session = read_and_parse_session(&store.resolve_memory_file(&relative)?)?;
    let said: Vec<_> = session.blocks.into_iter().filter(|b| b.role == "user").collect();
    let (count, last) = (said.len(), said.last().map(|b| b.block_id.clone()));
    let holding: Vec<_> = said.into_iter()
        .filter(|b| collapse_whitespace(&b.content).contains(quote))
        .collect();
    let found: Vec<_> = holding.iter().map(|b| b.block_id.clone()).collect();
    let pinned = |b: &MessageBlock| block.is_none_or(|id| b.block_id == id.trim());
    if let Some(hit) = holding.into_iter().rev().find(pinned) {
        return Ok(hit);
    }
    match (last, block) {
        (None, _) => bail!("本会话还没有记录到用户消息"),
        (_, Some(id)) if !found.is_empty() => {
            bail!("--quote 不在用户消息 {} 里，它在 {}；去掉 --block 会自动定位", id.trim(), found.join("、"))
        }
        (Some(last), _) => bail!(
            "--quote 不在本会话的 {count} 条用户消息里（最后一条是 {last}）。请逐字摘取连续的一段原话，不要改写或拼接两处"
        ),
    }
}
