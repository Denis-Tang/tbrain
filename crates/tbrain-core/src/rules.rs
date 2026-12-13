use crate::config::{atomic_write, ProjectConfig, TbrainConfig};
use crate::contract::{
    inspect_git_state, load_contract, path_matches_any, FeatureSpec, GitSnapshot, RepoContract,
};
use crate::flag::{pending_statuses, FlagStatus};
use crate::storage::{
    parse_source_ref_blocks, CandidateRule, IndexMeta, LongTermRule, PendingChange, ProjectStore,
    RetiredRule, SessionIndexEntry,
};
use crate::verify::{
    load_latest_verify, load_ratchet, resolve_project_and_repo, RatchetState, VerificationArtifact,
};
use anyhow::{anyhow, Result};
use chrono::{Local, Utc};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PendingRule {
    #[serde(flatten)]
    pub change: PendingChange,
    #[serde(default)]
    pub status: FlagStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub superseded_by: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub superseded_at: Option<String>,
    #[serde(skip)]
    in_chain: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MemoryRules {
    pub project: ProjectConfig,
    pub rules: Vec<LongTermRule>,
    pub pending: Vec<PendingRule>,
    pub candidate_rules: Vec<CandidateRule>,
    pub sessions: Vec<SessionIndexEntry>,
}

#[derive(Default)]
pub struct Governance {
    pub repo_dir: String,
    pub git: GitSnapshot,
    pub contract: Option<RepoContract>,
    pub impacted_features: Vec<ImpactedFeatureView>,
    pub ratchet: RatchetState,
    pub hardening_suggestions: Vec<HardeningSuggestion>,
    pub latest_verify: Option<VerificationArtifact>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HardeningSuggestion {
    pub id: String,
    pub rule_id: String,
    pub symptom: String,
    pub suggested_kind: String, // "check" | "fitness"
    pub suggested_snippet: String,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EffectiveRule {
    pub id: String,
    pub level: String, // "L1" | "L2" | "L3"
    pub text: String,
    pub enforcement: String, // "pending_override" | "hard_gate" | "prose_only"
    pub source_ref: String,
    #[serde(default)]
    pub linked_check: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImpactedFeatureView {
    pub id: String,
    pub name: String,
    pub checks: Vec<String>,
    pub matched_files: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EffectiveRulesReport {
    pub project_id: String,
    pub project_name: String,
    pub repo_dir: String,
    pub git: GitSnapshot,
    pub contract_present: bool,
    pub ratchet: RatchetState,
    pub pending_overrides: Vec<PendingRule>,
    pub effective_rules: Vec<EffectiveRule>,
    #[serde(default)]
    pub candidate_rules: Vec<CandidateRule>,
    pub features: Vec<FeatureSpec>,
    pub impacted_features: Vec<ImpactedFeatureView>,
    pub hardening_suggestions: Vec<HardeningSuggestion>,
    pub latest_verify_passed: Option<bool>,
    pub latest_verify_at: Option<String>,
}

pub fn hardening_path(store: &ProjectStore) -> PathBuf {
    store.root.join("state").join("hardening.json")
}

pub fn load_hardening_suggestions(store: &ProjectStore) -> Vec<HardeningSuggestion> {
    let p = hardening_path(store);
    if !p.exists() {
        return Vec::new();
    }
    fs::read_to_string(&p)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

pub fn save_hardening_suggestions(
    store: &ProjectStore,
    items: &[HardeningSuggestion],
) -> Result<()> {
    let json = serde_json::to_string_pretty(items)?;
    atomic_write(&hardening_path(store), json.as_bytes())
}

fn memory_project<'a>(cfg: &'a TbrainConfig, project_id: &str) -> Result<&'a ProjectConfig> {
    cfg.projects
        .iter()
        .find(|p| p.id == project_id || p.name.eq_ignore_ascii_case(project_id))
        .ok_or_else(|| anyhow!("未找到项目: {project_id}"))
}

/// Resolve memory without opening the worktree or reading governance state.
pub fn resolve_memory_rules(cfg: &TbrainConfig, project_id: &str) -> Result<MemoryRules> {
    let project = memory_project(cfg, project_id)?;
    let store = ProjectStore::new(&cfg.memory_root, &project.id, &project.name);
    store.ensure_initialized()?;
    let meta = store.load_index_meta()?;
    let changes = store.load_pending()?;
    let pending = changes
        .iter()
        .zip(pending_statuses(&changes))
        .map(|(change, status)| PendingRule {
            change: change.clone(),
            status: status.status,
            superseded_by: status.superseded_by.map(str::to_owned),
            superseded_at: status.superseded_at.map(str::to_owned),
            in_chain: status.in_chain,
        })
        .collect();
    Ok(MemoryRules {
        project: project.clone(),
        rules: meta.rules,
        pending,
        candidate_rules: meta.candidate_rules,
        sessions: meta.sessions,
    })
}

pub fn resolve_governance(
    cfg: &TbrainConfig,
    project_id: &str,
    repo_override: Option<&Path>,
) -> Result<Governance> {
    let (proj, repo_dir) = resolve_project_and_repo(cfg, project_id, repo_override)?;
    if !repo_dir.is_dir() {
        return Err(anyhow!("仓库目录不存在: {}", repo_dir.display()));
    }
    // `verify` runs contracts in non-Git directories too, so a missing HEAD only empties the Git view.
    let git = inspect_git_state(&repo_dir);
    let contract = load_contract(&repo_dir)?.map(|(contract, _)| contract);
    let mut impacted_features = Vec::new();
    if let Some(contract) = &contract {
        for f in &contract.features {
            let matched: Vec<String> = git
                .changed_files
                .iter()
                .filter(|cf| path_matches_any(cf, &f.paths))
                .cloned()
                .collect();
            if !matched.is_empty() {
                impacted_features.push(ImpactedFeatureView {
                    id: f.id.clone(),
                    name: f.name.clone(),
                    checks: f.checks.clone(),
                    matched_files: matched,
                });
            }
        }
    }
    let store = ProjectStore::new(&cfg.memory_root, &proj.id, &proj.name);
    Ok(Governance {
        repo_dir: repo_dir.display().to_string(),
        git,
        contract,
        impacted_features,
        ratchet: load_ratchet(&store),
        hardening_suggestions: load_hardening_suggestions(&store),
        latest_verify: load_latest_verify(&store),
    })
}

/// L1 stays in the separate, status-labelled pending history.
pub fn effective_rules(rules: &[LongTermRule], contract: Option<&RepoContract>) -> Vec<EffectiveRule> {
    let mut effective_rules = Vec::new();

    // L3 rules from repo contract
    let mut l3_rule_ids = std::collections::HashSet::new();

    if let Some(contract) = contract {
        for r in &contract.rules {
            l3_rule_ids.insert(r.id.clone());
            let linked = r
                .check_id
                .clone()
                .or_else(|| r.fitness_id.clone());
            effective_rules.push(EffectiveRule {
                id: r.id.clone(),
                level: if linked.is_some() { "L3" } else { "L2" }.into(),
                text: r.text.clone(),
                enforcement: if linked.is_some() {
                    "hard_gate"
                } else {
                    "prose_only"
                }
                .into(),
                source_ref: ".tbrain/contract.toml".into(),
                linked_check: linked,
            });
        }
        // Also surface checks/fitness that have no explicit contract.rules entry
        for c in &contract.checks {
            if let Some(rid) = &c.rule_id {
                l3_rule_ids.insert(rid.clone());
            }
        }
        for f in &contract.fitness {
            if let Some(rid) = &f.rule_id {
                l3_rule_ids.insert(rid.clone());
            }
        }
    }

    // L2 rules from local INDEX.md metadata (upgrade to L3 if linked to contract check/fitness)
    for r in rules {
        if effective_rules.iter().any(|er| er.id == r.id) {
            continue;
        }
        let is_l3 = l3_rule_ids.contains(&r.id);
        effective_rules.push(EffectiveRule {
            id: r.id.clone(),
            level: if is_l3 { "L3" } else { "L2" }.into(),
            text: r.text.clone(),
            enforcement: if is_l3 { "hard_gate" } else { "prose_only" }.into(),
            source_ref: r.source_ref.clone(),
            linked_check: None,
        });
    }

    effective_rules
}

/// Preserve the flat `tbrain rules` report even when governance is unavailable.
pub fn resolve_effective_rules(
    cfg: &TbrainConfig,
    project_id: &str,
    repo_override: Option<&Path>,
) -> Result<EffectiveRulesReport> {
    let memory = resolve_memory_rules(cfg, project_id)?;
    let gov = resolve_governance(cfg, project_id, repo_override).unwrap_or_else(|err| {
        eprintln!("警告：无法加载治理信息，仅返回记忆规则（{err}）");
        Governance::default()
    });
    Ok(EffectiveRulesReport {
        project_id: memory.project.id,
        project_name: memory.project.name,
        repo_dir: gov.repo_dir,
        git: gov.git,
        contract_present: gov.contract.is_some(),
        ratchet: gov.ratchet,
        pending_overrides: memory.pending,
        effective_rules: effective_rules(&memory.rules, gov.contract.as_ref()),
        candidate_rules: memory.candidate_rules,
        features: gov.contract.map(|c| c.features).unwrap_or_default(),
        impacted_features: gov.impacted_features,
        hardening_suggestions: gov.hardening_suggestions,
        latest_verify_passed: gov.latest_verify.as_ref().map(|v| v.passed),
        latest_verify_at: gov.latest_verify.map(|v| v.timestamp),
    })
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
    Approve { rule: LongTermRule, retired: Vec<RetiredRule> },
    Reject { candidate: CandidateRule },
    Revoke { retired: RetiredRule },
    Replace { retired: RetiredRule, rule: LongTermRule },
    Reinstate { rule: LongTermRule },
}

impl RuleAction {
    /// Records the decision next to its evidence, or in `decisions.md` without one.
    pub(crate) fn record(self, store: &ProjectStore) -> Result<()> {
        let source = match &self {
            Self::Add { rule }
            | Self::Approve { rule, .. }
            | Self::Replace { rule, .. }
            | Self::Reinstate { rule } => rule.source_ref.clone(),
            Self::Reject { candidate } => candidate.source_ref.clone(),
            Self::Revoke { retired } => retired.source_ref.clone(),
        };
        let session = parse_source_ref_blocks(&source).map(|(path, _)| path);
        Decision { at: Utc::now(), action: self, reused_evidence: false }.write(store, session.as_deref())
    }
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
        meta.rules.retain(|rule| rule.id != retired.id);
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
        RuleAction::Add { rule } | RuleAction::Reinstate { rule } => activate(meta, rule),
        RuleAction::Approve { rule, retired } => {
            for r in retired {
                retire(meta, r);
            }
            activate(meta, rule);
        }
        RuleAction::Replace { retired, rule } => {
            retire(meta, retired);
            activate(meta, rule);
        }
        RuleAction::Revoke { retired } => retire(meta, retired),
        RuleAction::Reject { .. } => {}
    }
}

pub fn review_candidate_rule(
    cfg: &TbrainConfig,
    project_id: &str,
    _repo_override: Option<&Path>,
    candidate_id: &str,
    approve: bool,
) -> Result<()> {
    let project = memory_project(cfg, project_id)?;
    let store = ProjectStore::new(&cfg.memory_root, &project.id, &project.name);
    let _guard = store.lock()?;
    let mut meta = store.load_index_meta()?;
    let index = meta.candidate_rules.iter().position(|rule| rule.id == candidate_id)
        .ok_or_else(|| anyhow!("找不到候选规则: {candidate_id}"))?;
    let candidate = meta.candidate_rules.remove(index);
    if approve {
        let before = meta.retired_rules.len();
        let now = Utc::now();
        for id in candidate.supersedes_rule_id.as_deref().into_iter()
            .filter(|id| *id != candidate.id)
            .chain(std::iter::once(candidate.id.as_str()))
        {
            meta.retire_rule(id, Some(candidate.id.clone()), Some("候选规则已获批准".into()), now);
        }
        let rule = LongTermRule {
            id: candidate.id,
            text: candidate.text,
            source_ref: candidate.source_ref,
            updated_at: now.with_timezone(&Local).date_naive().to_string(),
            basis: candidate.basis,
            quote: candidate.quote,
            ..Default::default()
        };
        RuleAction::Approve {
            rule: rule.clone(), retired: meta.retired_rules[before..].to_vec(),
        }.record(&store)?;
        meta.rules.push(rule);
    } else {
        RuleAction::Reject { candidate }.record(&store)?;
    }
    store.write_index_and_meta(&meta)
}

pub fn render_rules_text(report: &EffectiveRulesReport) -> String {
    let mut out = String::new();
    out.push_str(&format!(
        "=== TBRAIN RULES · {} ({} @ {}) ===\n",
        report.project_name, report.git.branch, report.git.head_sha
    ));
    if !report.pending_overrides.is_empty() {
        out.push_str("\n[L1 · 尚未夜间合并的变更]\n");
        for status in &report.pending_overrides {
            let p = &status.change;
            let label = match &status.superseded_by {
                Some(id) => format!(" {}（已被 {id} 取代，勿用）", p.id),
                None if status.in_chain => format!(" {}（现行）", p.id),
                None => String::new(),
            };
            out.push_str(&format!(
                "  - [{} | {}]{label} {} 第{}轮({}) {}\n",
                p.kind.label(),
                p.user_timestamp,
                p.session_rel_path,
                p.round,
                p.block_id,
                p.note.as_deref().unwrap_or("")
            ));
        }
    }

    out.push_str("\n[已沉淀规则（L3=程序硬门禁 / L2=待加固文字）]\n");
    if report.effective_rules.is_empty() {
        out.push_str("  （暂无）\n");
    } else {
        for r in &report.effective_rules {
            out.push_str(&format!(
                "  - [{} | {}] {} {} (出处: {})\n",
                r.level, r.enforcement, r.id, r.text, r.source_ref
            ));
        }
    }

    if !report.candidate_rules.is_empty() {
        out.push_str("\n[待审批规则]\n");
        for rule in &report.candidate_rules {
            out.push_str(&format!(
                "  - {} {} ({} | {}; 出处: {})\n",
                rule.id, rule.text, rule.basis, rule.reason, rule.source_ref
            ));
            out.push_str(&format!(
                "    tbrain rules --project \"{}\" --approve {} | tbrain rules --project \"{}\" --reject {}\n",
                report.project_id, rule.id, report.project_id, rule.id
            ));
        }
    }

    if !report.impacted_features.is_empty() {
        out.push_str("\n[当前 Git 改动命中的用户功能（Feature Map）]\n");
        for f in &report.impacted_features {
            out.push_str(&format!(
                "  - {} ({}) -> 关联检查: [{}] | 改动文件: {}\n",
                f.name,
                f.id,
                f.checks.join(", "),
                f.matched_files.join(", ")
            ));
        }
    }

    if !report.hardening_suggestions.is_empty() {
        out.push_str("\n[Dreaming 待加固建议（文字规则 -> 硬门禁）]\n");
        for s in &report.hardening_suggestions {
            out.push_str(&format!(
                "  - [{}] 规则 {} -> 建议升级为 {}: {}\n",
                s.id, s.rule_id, s.suggested_kind, s.symptom
            ));
        }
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
    }
}
