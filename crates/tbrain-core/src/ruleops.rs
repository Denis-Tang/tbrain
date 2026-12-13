//! `tbrain flag`: the only writer of long-term rules (docs/MEMORY_RULES.md §3).
//! The agent supplies the semantic judgement; everything else is checked here.
use crate::config::TbrainConfig;
use crate::flag::{resolve_session, session_user_block};
use crate::rules::{apply_decision, Decision, RuleAction};
use crate::storage::{
    collapse_whitespace, source_ref_basis, IndexMeta, LongTermRule, ProjectStore, RetiredRule,
    RuleLevel,
};
use anyhow::{anyhow, bail, Result};
use chrono::{Local, Utc};
use serde::Serialize;
use serde_json::json;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RuleOp {
    Add,
    Supersede,
    Retire,
}

impl RuleOp {
    fn name(self) -> &'static str {
        match self {
            Self::Add => "add",
            Self::Supersede => "supersede",
            Self::Retire => "retire",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RuleScope {
    Project,
    /// The worktree the flagging session runs in.
    Worktree,
}

#[derive(Debug, Clone)]
pub struct RuleRequest {
    pub project_id: String,
    pub host_key: String,
    pub op: RuleOp,
    /// Words from the evidence message that locate the requirement.
    pub quote: Option<String>,
    /// User block of this session holding the evidence; the latest one by default.
    pub block: Option<String>,
    /// Re-read the target's existing evidence instead of a new user message.
    pub reuse_evidence: bool,
    pub level: Option<RuleLevel>,
    pub scope: Option<RuleScope>,
    pub title: Option<String>,
    pub target: Option<String>,
    pub base_version: Option<u32>,
}

#[derive(Debug, Clone, Serialize)]
pub struct RuleOutcome {
    /// `add`, `supersede`, `retire`, or `unchanged` when an identical rule is already active.
    pub action: &'static str,
    pub rule: LongTermRule,
}

pub fn apply_rule_request(cfg: &TbrainConfig, req: &RuleRequest) -> Result<RuleOutcome> {
    let project = cfg
        .projects
        .iter()
        .find(|p| p.id == req.project_id || p.name.eq_ignore_ascii_case(&req.project_id))
        .ok_or_else(|| anyhow!("未找到项目: {}", req.project_id))?;
    let store = ProjectStore::new(&cfg.memory_root, &project.id, &project.name);
    let _guard = store.lock()?;
    store.ensure_initialized()?;
    let session = resolve_session(&store, &req.host_key)?;
    let mut meta = store.load_index_meta()?;
    let op = req.op.name();

    let target = match req.op {
        RuleOp::Add => {
            if req.target.is_some() || req.base_version.is_some() || req.reuse_evidence {
                bail!("add 不接受 --target、--base-version 或 --reuse-evidence");
            }
            None
        }
        RuleOp::Supersede | RuleOp::Retire => {
            let id = req.target.as_deref().ok_or_else(|| anyhow!("{op} 需要 --target <规则 ID>"))?;
            let rule = meta.rules.iter().find(|r| r.id == id).cloned().ok_or_else(|| {
                anyhow!("规则 {id} 不存在或已撤销，先用 `rules` 查看当前生效的规则")
            })?;
            let base = req
                .base_version
                .ok_or_else(|| anyhow!("{op} 需要 --base-version（{id} 当前是 v{}）", rule.version))?;
            if base != rule.version {
                // A stale view must change nothing; keep what was attempted as evidence.
                let line = json!({
                    "at": Utc::now(), "op": op, "target": id, "base_version": base,
                    "current_version": rule.version, "block": req.block, "quote": req.quote,
                });
                store.append_session_records(&session.session_rel_path, &format!("- [CONFLICT] {line}"))?;
                let (excerpt, _) = evidence_excerpt(&store, &rule, EXCERPT_CHARS);
                bail!(
                    "{id} 已是 v{}（你基于 v{base}），本次未改动规则。当前版本：{}（{}，出处 {}）\n原话：{excerpt}\n请按当前版本重新判断；仍需修改时用 --base-version {} 再提交。",
                    rule.version, rule.text, rule.level.label(), rule.source_ref, rule.version
                );
            }
            Some(rule)
        }
    };

    let (source_ref, quote, evidence_at) = match (&target, req.reuse_evidence) {
        (Some(rule), true) => {
            if req.quote.is_some() || req.block.is_some() {
                bail!("--reuse-evidence 沿用 {} 的原依据，不要再给 --quote 或 --block", rule.id);
            }
            (rule.source_ref.clone(), rule.quote.clone().unwrap_or_default(), rule.evidence_at.clone())
        }
        _ => {
            let quote = collapse_whitespace(req.quote.as_deref().unwrap_or_default());
            if quote.is_empty() {
                bail!("需要 --quote：用户原话中表明这项要求的一段原文");
            }
            let block = session_user_block(&store, &session, req.block.as_deref())?;
            if !collapse_whitespace(&block.content).contains(&quote) {
                bail!("--quote 不在用户消息 {} 里，请逐字摘取原文", block.block_id);
            }
            let source = format!("{}#{}", session.session_rel_path.replace('\\', "/"), block.block_id);
            (source, quote, Some(block.timestamp))
        }
    };

    let worktree = match (req.scope, &target) {
        (Some(RuleScope::Project), _) => None,
        (Some(RuleScope::Worktree), _) => Some(session.worktree.clone().ok_or_else(|| {
            anyhow!("本会话没有记录工作树，不能用 --scope worktree")
        })?),
        (None, Some(rule)) => rule.worktree.clone(),
        (None, None) if req.op == RuleOp::Add => bail!("add 需要 --scope project|worktree"),
        (None, None) => None,
    };
    let title = req.title.as_deref().map(str::trim).filter(|t| !t.is_empty()).map(str::to_string);
    let now = Utc::now();
    let today = now.with_timezone(&Local).date_naive().to_string();

    let action = match (req.op, target) {
        (RuleOp::Add, _) => {
            let title = title.ok_or_else(|| anyhow!("add 需要 --title"))?;
            let level = req.level.ok_or_else(|| anyhow!("add 需要 --level constraint|principle|decision"))?;
            if let Some(existing) = meta.rules.iter().find(|r| {
                r.source_ref == source_ref && r.quote.as_deref() == Some(quote.as_str()) && r.text == title
            }) {
                return Ok(RuleOutcome { action: "unchanged", rule: existing.clone() });
            }
            RuleAction::Add {
                rule: LongTermRule {
                    id: next_rule_id(&meta),
                    text: title,
                    basis: source_ref_basis(&source_ref).into(),
                    source_ref,
                    updated_at: today,
                    quote: Some(quote),
                    version: 1,
                    level,
                    worktree,
                    evidence_at,
                },
            }
        }
        (RuleOp::Supersede, Some(old)) => {
            let rule = LongTermRule {
                id: old.id.clone(),
                text: title.ok_or_else(|| anyhow!("supersede 需要 --title"))?,
                basis: source_ref_basis(&source_ref).into(),
                source_ref,
                updated_at: today,
                quote: Some(quote),
                version: old.version + 1,
                level: req.level.unwrap_or(old.level),
                worktree,
                evidence_at,
            };
            let reason = format!("被 v{} 取代", rule.version);
            RuleAction::Replace { retired: retired_from(&old, now, Some(old.id.clone()), reason), rule }
        }
        (RuleOp::Retire, Some(old)) => {
            let reason = match req.reuse_evidence {
                true => "沿用原依据撤销".to_string(),
                false => format!("撤销依据 {source_ref}「{quote}」"),
            };
            RuleAction::Revoke { retired: retired_from(&old, now, None, reason) }
        }
        _ => unreachable!("supersede and retire always have a target"),
    };

    let decision = Decision { at: now, action, reused_evidence: req.reuse_evidence };
    decision.write(&store, Some(&session.session_rel_path))?;
    apply_decision(&mut meta, &decision);
    store.write_index_and_meta(&meta)?;
    let rule = match &decision.action {
        RuleAction::Add { rule } | RuleAction::Replace { rule, .. } => rule.clone(),
        RuleAction::Revoke { retired } => LongTermRule {
            id: retired.id.clone(),
            text: retired.text.clone(),
            source_ref: retired.source_ref.clone(),
            version: retired.version,
            ..Default::default()
        },
        _ => unreachable!(),
    };
    Ok(RuleOutcome { action: op, rule })
}

fn retired_from(rule: &LongTermRule, at: chrono::DateTime<Utc>, by: Option<String>, reason: String) -> RetiredRule {
    RetiredRule {
        id: rule.id.clone(),
        text: rule.text.clone(),
        source_ref: rule.source_ref.clone(),
        retired_at: at.to_rfc3339(),
        superseded_by: by,
        reason: Some(reason),
        version: rule.version,
    }
}

/// `R<n>` one above every numbered rule ever issued, so IDs are never reused.
fn next_rule_id(meta: &IndexMeta) -> String {
    let ids = meta.rules.iter().map(|r| &r.id).chain(meta.retired_rules.iter().map(|r| &r.id));
    let max = ids.filter_map(|id| id.strip_prefix('R')?.parse::<u32>().ok()).max().unwrap_or(0);
    format!("R{}", max + 1)
}

/// Characters of evidence shown before falling back to a read command.
pub const EXCERPT_CHARS: usize = 300;

/// The rule's whole evidence message, or a window of `limit` characters centred on its quote.
/// Returns the text and whether it was cut.
pub fn evidence_excerpt(store: &ProjectStore, rule: &LongTermRule, limit: usize) -> (String, bool) {
    let Ok((_, blocks)) = store.validated_source_blocks(&rule.source_ref, true) else {
        return ("（原话无法读取）".into(), false);
    };
    let Some(block) = blocks.last() else {
        return ("（原话无法读取）".into(), false);
    };
    let text: Vec<char> = collapse_whitespace(&block.content).chars().collect();
    if text.len() <= limit {
        return (text.into_iter().collect(), false);
    }
    let quote: Vec<char> = rule.quote.as_deref().map(collapse_whitespace).unwrap_or_default().chars().collect();
    let at = (!quote.is_empty())
        .then(|| text.windows(quote.len()).position(|w| w == quote.as_slice()))
        .flatten()
        .unwrap_or(0);
    let centre = at + quote.len() / 2;
    let start = centre.saturating_sub(limit / 2).min(text.len() - limit);
    let mut out = String::new();
    if start > 0 {
        out.push('…');
    }
    out.extend(&text[start..start + limit]);
    if start + limit < text.len() {
        out.push('…');
    }
    (out, true)
}
