//! `tbrain flag`: the only writer of long-term rules (docs/MEMORY_RULES.md §3).
//! The agent supplies the semantic judgement; everything else is checked here.
use crate::config::TbrainConfig;
use crate::flag::{quoted_user_block, resolve_session};
use crate::rules::{apply_decision, Decision, RuleAction};
use crate::storage::{
    collapse_whitespace, parse_flexible_timestamp, parse_source_ref, read_and_parse_session,
    IndexMeta, LongTermRule, ProjectStore, Repeat, RetiredRule, RuleLevel,
};
use anyhow::{anyhow, bail, Context, Result};
use chrono::{Local, Utc};
use serde::Serialize;
use serde_json::json;

#[cfg(test)]
mod crash_tests;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RuleOp {
    Add,
    Supersede,
    Retire,
    /// The user said an existing rule again; only counted.
    Repeat,
}

impl RuleOp {
    fn name(self) -> &'static str {
        match self {
            Self::Add => "add",
            Self::Supersede => "supersede",
            Self::Retire => "retire",
            Self::Repeat => "repeat",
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
    /// Pins the user block holding the evidence; by default the latest one with the quote.
    pub block: Option<String>,
    /// Re-read the target's existing evidence instead of a new user message.
    pub reuse_evidence: bool,
    pub level: Option<RuleLevel>,
    pub scope: Option<RuleScope>,
    pub title: Option<String>,
    pub target: Option<String>,
    pub base_version: Option<u32>,
    /// Directory flag runs in; `--scope worktree` uses its worktree when known.
    pub cwd: Option<std::path::PathBuf>,
}

#[derive(Debug, Clone, Serialize)]
pub struct RuleOutcome {
    /// `add`, `supersede`, `retire`, `repeat`, or `unchanged` when this is already on record.
    pub action: &'static str,
    pub rule: LongTermRule,
}

pub fn apply_rule_request(cfg: &TbrainConfig, req: &RuleRequest) -> Result<RuleOutcome> {
    let mut written = false;
    apply_request(cfg, req, &mut written).map_err(|err| {
        if written {
            err.context("决定已写入，下次读取即生效。索引更新失败，不要重复提交")
        } else {
            anyhow!("决定未写入。{err:#}")
        }
    })
}

fn apply_request(cfg: &TbrainConfig, req: &RuleRequest, written: &mut bool) -> Result<RuleOutcome> {
    // Subagents never write memory (MEMORY_RULES S17). Only an explicit marker counts here:
    // the main agent's own shell also descends from the agent process.
    let marked = |name: &str, values: &[&str]| {
        std::env::var(name).is_ok_and(|v| values.contains(&v.trim().to_ascii_lowercase().as_str()))
    };
    if marked("TBRAIN_ROLE", &["worker", "subagent"]) || marked("TBRAIN_IGNORE", &["1", "true", "yes"]) {
        bail!("当前进程标记为子任务（TBRAIN_ROLE/TBRAIN_IGNORE），不能修改项目规则");
    }
    let project = cfg
        .projects
        .iter()
        .find(|p| p.id == req.project_id || p.name.eq_ignore_ascii_case(&req.project_id))
        .ok_or_else(|| anyhow!("未找到项目: {}", req.project_id))?;
    let store = ProjectStore::new(&cfg.memory_root, &project.id, &project.name);
    let _guard = store.lock()?;
    store.ensure_initialized()?;
    let session = resolve_session(&store, &req.host_key)?;
    let mut meta = store.index_for_update()?;
    let op = req.op.name();

    // 1. Target and evidence. Nothing is written until every check has passed.
    let target = match req.op {
        RuleOp::Add => {
            if req.target.is_some() || req.base_version.is_some() || req.reuse_evidence {
                bail!("add 不接受 --target、--base-version 或 --reuse-evidence");
            }
            None
        }
        RuleOp::Supersede | RuleOp::Retire | RuleOp::Repeat => {
            if req.op == RuleOp::Repeat
                && (req.title.is_some() || req.level.is_some() || req.scope.is_some() || req.reuse_evidence)
            {
                bail!("repeat 只记一次重复，不改规则；要改标题、级别或范围用 supersede");
            }
            let id = req.target.as_deref().ok_or_else(|| anyhow!("{op} 需要 --target <规则 ID>"))?;
            let rule = meta.rules.iter().find(|r| r.id == id).cloned().ok_or_else(|| {
                anyhow!("规则 {id} 不存在或已撤销，先用 `rules` 查看当前生效的规则")
            })?;
            // Counting a repetition changes nothing an outdated view could get wrong.
            let base = req
                .base_version
                .or_else(|| (req.op == RuleOp::Repeat).then_some(rule.version))
                .ok_or_else(|| anyhow!("{op} 需要 --base-version（{id} 当前是 v{}）", rule.version))?;
            Some((rule, base))
        }
    };
    let (source_ref, quote, evidence_at) = match (&target, req.reuse_evidence) {
        (Some((rule, _)), true) => {
            if req.quote.is_some() || req.block.is_some() {
                bail!("--reuse-evidence 沿用 {} 的原依据，不要再给 --quote 或 --block", rule.id);
            }
            (rule.source_ref.clone(), rule.quote.clone(), rule.evidence_at.clone())
        }
        _ => {
            let quote = collapse_whitespace(req.quote.as_deref().unwrap_or_default());
            if quote.is_empty() {
                bail!("需要 --quote：用户原话中表明这项要求的一段原文");
            }
            let block = quoted_user_block(&store, &session, &quote, req.block.as_deref())?;
            let source = format!("{}#{}", session.session_rel_path.replace('\\', "/"), block.block_id);
            (source, Some(quote), Some(block.timestamp))
        }
    };

    // 2. A stale view changes nothing; the attempt stays in the session as evidence.
    if let Some((rule, base)) = &target {
        if *base != rule.version {
            let line = json!({
                "at": Utc::now(), "op": op, "target": rule.id, "base_version": base,
                "current_version": rule.version, "source_ref": source_ref, "quote": quote,
            });
            store.append_session_records(&session.session_rel_path, &format!("- [CONFLICT] {line}"))?;
            let (excerpt, _) = evidence_excerpt(&store, rule, EXCERPT_CHARS);
            bail!(
                "{} 已是 v{}（你基于 v{base}），本次未改动规则。当前版本：{}（{}，出处 {}）\n原话：{excerpt}\n请按当前版本重新判断；仍需修改时用 --base-version {} 再提交。",
                rule.id, rule.version, rule.text, rule.level.label(), rule.source_ref, rule.version
            );
        }
    }
    let target = target.map(|(rule, _)| rule);

    // 3. Scope: a worktree is the one the evidence was spoken in.
    let worktree = match (req.scope, &target) {
        (Some(RuleScope::Project), _) => None,
        (Some(RuleScope::Worktree), _) => {
            let here = req.cwd.as_deref().and_then(crate::gitinfo::worktree_of)
                .map(|w| crate::gitinfo::display_path(&w.top));
            let spoken_in = if req.reuse_evidence {
                evidence_worktree(&store, &source_ref)
            } else {
                here.or_else(|| session.worktree.clone())
            };
            Some(spoken_in.ok_or_else(|| anyhow!("依据所在的会话没有记录工作树，不能用 --scope worktree"))?)
        }
        (None, Some(rule)) => rule.worktree.clone(),
        (None, None) if req.op == RuleOp::Add => bail!("add 需要 --scope project|worktree"),
        (None, None) => None,
    };
    let level = req.level.or(target.as_ref().map(|r| r.level));
    let title = req.title.as_deref().map(str::trim).filter(|t| !t.is_empty()).map(str::to_string)
        .or_else(|| target.as_ref().map(|r| r.text.clone()));

    // 4. The user's later words win: nothing said before the rule was last stated can change it.
    let said = |at: Option<&str>| at.and_then(parse_flexible_timestamp);
    let last_stated = target.as_ref().and_then(|r| {
        r.repeats.iter().map(|again| said(Some(&again.evidence_at))).chain([said(r.evidence_at.as_deref())]).flatten().max()
    });
    let outdated = said(evidence_at.as_deref()).zip(last_stated).is_some_and(|(new, last)| new < last);
    if let Some(old) = target.as_ref().filter(|r| outdated && req.op != RuleOp::Repeat && !req.reuse_evidence && source_ref != r.source_ref) {
        bail!(
            "这句话比 {} 现有的依据（或用户最近一次重申）更早，不能用来修改或撤销它。请引用用户后来说的话；只纠正记错的标题、级别或范围，用 --reuse-evidence。",
            old.id
        );
    }
    // A constraint is only retired, downgraded or narrowed on new user words.
    if let Some(old) = target.as_ref().filter(|r| r.level == RuleLevel::Constraint) {
        let weakens = match req.op {
            RuleOp::Retire => true,
            RuleOp::Repeat => false,
            _ => level != Some(RuleLevel::Constraint) || (worktree.is_some() && worktree != old.worktree),
        };
        if weakens && source_ref == old.source_ref {
            bail!(
                "{} 是硬约束：撤销、降级或缩小范围必须以用户的新消息为依据，不能沿用原依据或更早的话。请先向用户确认，再引用用户的回答。",
                old.id
            );
        }
    }

    let now = Utc::now();
    let today = now.with_timezone(&Local).date_naive().to_string();
    let previous = target.clone();
    let action = match (req.op, target) {
        (RuleOp::Add, _) => {
            let title = title.ok_or_else(|| anyhow!("add 需要 --title"))?;
            let level = level.ok_or_else(|| anyhow!("add 需要 --level constraint|principle|decision"))?;
            if let Some(existing) = meta.rules.iter().find(|r| {
                r.source_ref == source_ref && r.quote == quote && r.text == title
            }) {
                if existing.level != level || existing.worktree != worktree {
                    bail!("{} 已记录同一原话；要改级别或范围，请用 --op supersede --target {}", existing.id, existing.id);
                }
                return Ok(RuleOutcome { action: "unchanged", rule: existing.clone() });
            }
            // Replay evaluation: a repeated correction was re-added under the same title.
            let same_title = |r: &&LongTermRule| collapse_whitespace(&r.text).to_lowercase()
                == collapse_whitespace(&title).to_lowercase();
            if let Some(existing) = meta.rules.iter().find(same_title) {
                bail!(
                    "已有同名规则 {} v{}「{}」。用户只是又强调或纠正了一次，用 --op repeat --target {}；要求本身有变化，用 --op supersede --target {} --base-version {}",
                    existing.id, existing.version, existing.text, existing.id, existing.id, existing.version
                );
            }
            // Words that already gave way to later ones do not come back as a new rule.
            let gone = meta.retired_rules.iter().find(|r| {
                r.source_ref == source_ref && collapse_whitespace(&r.text).to_lowercase() == collapse_whitespace(&title).to_lowercase()
            });
            if let Some(gone) = gone {
                let state = if gone.superseded_by.is_some() { "已被新版本取代" } else { "已撤销" };
                bail!(
                    "这句话记过规则 {} v{}「{}」，后来{state}（{}），不能再当作新要求。用户要恢复它，请引用用户后来说的话。",
                    gone.id, gone.version, gone.text, gone.reason.as_deref().unwrap_or_default()
                );
            }
            RuleAction::Add {
                rule: LongTermRule {
                    id: next_rule_id(&meta),
                    text: title,
                    source_ref,
                    updated_at: today,
                    quote,
                    version: 1,
                    level,
                    worktree,
                    evidence_at,
                    repeats: Vec::new(),
                },
            }
        }
        (RuleOp::Supersede, Some(old)) => {
            let rule = LongTermRule {
                id: old.id.clone(),
                text: title.unwrap_or_default(),
                source_ref,
                updated_at: today,
                quote,
                version: old.version + 1,
                level: level.unwrap_or(old.level),
                worktree,
                evidence_at,
                repeats: old.repeats.clone(),
            };
            let unchanged = rule.text == old.text && rule.source_ref == old.source_ref
                && rule.quote == old.quote && rule.level == old.level && rule.worktree == old.worktree;
            if unchanged {
                bail!("这次修订与 {} v{} 完全相同，未记录", old.id, old.version);
            }
            let reason = format!("被 v{} 取代", rule.version);
            RuleAction::Replace { retired: retired_from(&old, now, Some(old.id.clone()), reason), rule }
        }
        (RuleOp::Retire, Some(old)) => {
            let reason = match (req.reuse_evidence, &quote) {
                (false, Some(quote)) => format!("撤销依据 {source_ref}「{quote}」"),
                _ => "沿用原依据撤销".to_string(),
            };
            RuleAction::Revoke { retired: retired_from(&old, now, None, reason) }
        }
        (RuleOp::Repeat, Some(rule)) => {
            if rule.repeats.iter().any(|known| known.source_ref == source_ref) {
                return Ok(RuleOutcome { action: "unchanged", rule });
            }
            let at = evidence_at.unwrap_or_default();
            let later = parse_flexible_timestamp(&at)
                .zip(rule.evidence_at.as_deref().and_then(parse_flexible_timestamp))
                .is_none_or(|(new, first)| new >= first);
            if source_ref == rule.source_ref || !later {
                bail!("这句话是 {} 的原依据或比它更早，不算重复；请引用用户后来再次强调的那句话", rule.id);
            }
            let repeat = Repeat { source_ref, quote: quote.unwrap_or_default(), evidence_at: at };
            RuleAction::Repeat { id: rule.id, repeat }
        }
        _ => unreachable!("every other operation has a target"),
    };

    let decision = Decision { at: now, action, reused_evidence: req.reuse_evidence };
    store.mark_index_stale().context("无法标记索引过期")?;
    decision.write(&store, &session.session_rel_path)?;
    *written = true;
    apply_decision(&mut meta, &decision);
    store.write_index_and_meta(&meta)?;
    let rule = match &decision.action {
        RuleAction::Add { rule } | RuleAction::Replace { rule, .. } => rule.clone(),
        RuleAction::Revoke { .. } => previous.expect("retire has a target"),
        RuleAction::Repeat { id, .. } => {
            meta.rules.iter().find(|r| r.id == *id).cloned().expect("repeat has a target")
        }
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

/// Worktree recorded in the header of the session that holds `source_ref`.
fn evidence_worktree(store: &ProjectStore, source_ref: &str) -> Option<String> {
    let (path, _) = parse_source_ref(source_ref)?;
    let session = read_and_parse_session(&store.resolve_memory_file(&path).ok()?).ok()?;
    (!session.worktree.is_empty()).then_some(session.worktree)
}

/// `R<n>` one above every numbered rule ever issued, so IDs are never reused.
fn next_rule_id(meta: &IndexMeta) -> String {
    let ids = meta.rules.iter().map(|r| &r.id)
        .chain(meta.retired_rules.iter().map(|r| &r.id))
        .chain(meta.damaged.iter().flat_map(|d| &d.rules));
    let max = ids.filter_map(|id| id.strip_prefix('R')?.parse::<u32>().ok()).max().unwrap_or(0);
    format!("R{}", max + 1)
}

/// Characters of evidence shown before falling back to a read command.
pub const EXCERPT_CHARS: usize = 300;

/// The rule's whole evidence message, or a window of `limit` characters centred on its quote.
/// Returns the text and whether it was cut.
pub fn evidence_excerpt(store: &ProjectStore, rule: &LongTermRule, limit: usize) -> (String, bool) {
    let Ok(block) = store.cited_user_block(&rule.source_ref) else {
        let left = rule.quote.as_deref().map(collapse_whitespace).filter(|q| !q.is_empty());
        return (left.map_or("（原话无法读取）".into(), |q| format!("{q}（原会话读不到了，只剩这一段）")), false);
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
