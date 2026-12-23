use crate::config::{atomic_write, ProjectConfig, TbrainConfig};
use crate::ruleops::{evidence_excerpt, EXCERPT_CHARS};
use crate::storage::{
    IndexMeta, LongTermRule, ProjectStore, Repeat, RetiredRule,
    SessionIndexEntry,
};
use anyhow::{anyhow, Result};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use std::fs;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MemoryRules {
    pub project: ProjectConfig,
    pub rules: Vec<LongTermRule>,
    pub sessions: Vec<SessionIndexEntry>,
}

fn memory_project<'a>(cfg: &'a TbrainConfig, project_id: &str) -> Result<&'a ProjectConfig> {
    cfg.projects
        .iter()
        .find(|p| p.id == project_id || p.name.eq_ignore_ascii_case(project_id))
        .ok_or_else(|| anyhow!("未找到项目: {project_id}"))
}

pub fn resolve_memory_rules(cfg: &TbrainConfig, project_id: &str) -> Result<MemoryRules> {
    let project = memory_project(cfg, project_id)?;
    let store = ProjectStore::new(&cfg.memory_root, &project.id, &project.name);
    let meta = store.load_index_meta()?;
    Ok(MemoryRules { project: project.clone(), rules: meta.rules, sessions: meta.sessions })
}

/// One entry of the rule history. Replaying all decisions in `at` order with
/// [`apply_decision`] yields the current rules; see docs/MEMORY_RULES.md.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct Decision {
    pub at: chrono::DateTime<Utc>,
    #[serde(flatten)]
    pub action: RuleAction,
    /// The change re-reads the target's existing evidence instead of a new user message.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub reused_evidence: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub(crate) enum RuleAction {
    Add { rule: LongTermRule },
    Revoke { retired: RetiredRule },
    Replace { retired: RetiredRule, rule: LongTermRule },
    /// The user had to say rule `id` again.
    Repeat { id: String, repeat: Repeat },
}

impl Decision {
    /// Appends the decision to `session`'s change section, or to `decisions.md`.
    pub(crate) fn write(&self, store: &ProjectStore, session: Option<&str>) -> Result<()> {
        let line = format!("- [DECISION] {}", serde_json::to_string(self)?);
        if let Some(path) = session {
            if store.root.join(path).try_exists()? {
                return store.append_session_records(path, &line);
            }
        }
        let path = store.root.join("decisions.md");
        let mut raw = if path.try_exists()? {
            fs::read_to_string(&path)?
        } else {
            "# 规则审批记录\n".into()
        };
        raw.push_str(&format!("\n{line}\n"));
        atomic_write(&path, raw.as_bytes())
    }
}

/// Where rule state changes. `tbrain flag` and `reindex` both go through here, so the
/// same decisions always produce the same rules.
pub(crate) fn apply_decision(meta: &mut IndexMeta, decision: &Decision) {
    fn retire(meta: &mut IndexMeta, retired: &RetiredRule) {
        meta.rules.retain(|rule| rule.id != retired.id || rule.version > retired.version);
        let known = meta.retired_rules.iter().any(|old| {
            old.id == retired.id && old.version == retired.version && old.retired_at == retired.retired_at
        });
        if !known {
            meta.retired_rules.push(retired.clone());
        }
    }
    fn activate(meta: &mut IndexMeta, rule: &LongTermRule) {
        meta.rules.retain(|old| old.id != rule.id);
        meta.rules.push(rule.clone());
    }
    // A version that has already been retired never comes back, whatever order equal or
    // skewed timestamps put the decisions in.
    let superseded = |meta: &IndexMeta, rule: &LongTermRule| {
        meta.retired_rules.iter().any(|old| old.id == rule.id && old.version >= rule.version)
    };
    match &decision.action {
        RuleAction::Add { rule } if superseded(meta, rule) => {}
        RuleAction::Replace { retired, rule } if superseded(meta, rule) => retire(meta, retired),
        RuleAction::Add { rule } => activate(meta, rule),
        RuleAction::Replace { retired, rule } => {
            retire(meta, retired);
            activate(meta, rule);
        }
        RuleAction::Revoke { retired } => retire(meta, retired),
        RuleAction::Repeat { id, repeat } => {
            if let Some(rule) = meta.rules.iter_mut().find(|rule| rule.id == *id) {
                if rule.repeats.iter().all(|known| known.source_ref != repeat.source_ref) {
                    rule.repeats.push(repeat.clone());
                }
            }
        }
    }
}

/// Every current rule with the user's own words, for `tbrain rules`.
pub fn render_rules_text(cfg: &TbrainConfig, memory: &MemoryRules) -> String {
    let project = &memory.project;
    let store = ProjectStore::new(&cfg.memory_root, &project.id, &project.name);
    let mut out = format!("{} · 现行长期规则 {} 条\n", project.name, memory.rules.len());
    for rule in memory.rules.iter().rev() {
        let scope = rule.worktree.as_deref().map_or("全项目".to_string(), |w| format!("仅工作树 {w}"));
        let (words, cut) = evidence_excerpt(&store, rule, EXCERPT_CHARS);
        out.push_str(&format!(
            "- {} v{} · {} · {scope}{} · {}\n  原话：「{words}」{}（出处 {}）\n",
            rule.id, rule.version, rule.level.label(), rule.repeat_note(), rule.text, if cut { "（节选）" } else { "" }, rule.source_ref
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rule(version: u32) -> LongTermRule {
        LongTermRule { id: "R1".into(), text: format!("v{version}"), version, ..Default::default() }
    }

    fn retired(version: u32) -> RetiredRule {
        RetiredRule { id: "R1".into(), text: format!("v{version}"), version, retired_at: "t".into(), ..Default::default() }
    }

    fn at(action: RuleAction) -> Decision {
        Decision { at: Utc::now(), action, reused_evidence: false }
    }

    #[test]
    fn replay_order_cannot_revive_a_retired_version() {
        // Revoke and the add it undoes, replayed in the wrong order.
        let mut meta = IndexMeta::default();
        apply_decision(&mut meta, &at(RuleAction::Revoke { retired: retired(1) }));
        apply_decision(&mut meta, &at(RuleAction::Add { rule: rule(1) }));
        assert!(meta.rules.is_empty());

        // A later version replayed before the add of v1 still wins.
        let mut meta = IndexMeta::default();
        apply_decision(&mut meta, &at(RuleAction::Replace { retired: retired(1), rule: rule(2) }));
        apply_decision(&mut meta, &at(RuleAction::Add { rule: rule(1) }));
        assert_eq!(meta.rules, [rule(2)]);

        // v3 replayed before v2: v2's replacement of v1 must not remove v3.
        let mut meta = IndexMeta::default();
        apply_decision(&mut meta, &at(RuleAction::Add { rule: rule(1) }));
        apply_decision(&mut meta, &at(RuleAction::Replace { retired: retired(2), rule: rule(3) }));
        apply_decision(&mut meta, &at(RuleAction::Replace { retired: retired(1), rule: rule(2) }));
        assert_eq!(meta.rules, [rule(3)]);
        apply_decision(&mut meta, &at(RuleAction::Revoke { retired: retired(1) }));
        assert_eq!(meta.rules, [rule(3)]);
    }
}
