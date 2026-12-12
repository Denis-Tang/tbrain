use crate::config::{atomic_write, TbrainConfig};
use crate::contract::{inspect_git_state, load_contract, path_matches_any, FeatureSpec, GitSnapshot};
use crate::flag::pending_statuses;
use crate::storage::{
    parse_source_ref_blocks, CandidateRule, LongTermRule, PendingChange, ProjectStore, RetiredRule,
};
use crate::verify::{load_latest_verify, load_ratchet, resolve_project_and_repo, RatchetState};
use anyhow::{anyhow, Result};
use chrono::{Local, Utc};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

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
    pub pending_overrides: Vec<PendingChange>,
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

/// Deterministic rule resolver (`tbrain rules`):
/// Combines Git repo contract (L3 hard checks + Feature Map), local long-term rules (L2),
/// and unmerged pending overrides (L1, newest user_timestamp first), highlighted by current `git diff`.
pub fn resolve_effective_rules(
    cfg: &TbrainConfig,
    project_id: &str,
    repo_override: Option<&Path>,
) -> Result<EffectiveRulesReport> {
    let (proj, repo_dir) = resolve_project_and_repo(cfg, project_id, repo_override)?;
    let store = ProjectStore::new(&cfg.memory_root, &proj.id, &proj.name);
    store.ensure_initialized()?;

    let git = inspect_git_state(&repo_dir);
    let contract_opt = load_contract(&repo_dir)?;
    let meta = store.load_index_meta()?;
    let pending = store.load_pending()?;
    let ratchet = load_ratchet(&store);
    let suggestions = load_hardening_suggestions(&store);
    let latest_verify = load_latest_verify(&store);

    let mut effective_rules = Vec::new();

    // L3 rules from repo contract
    let mut features = Vec::new();
    let mut impacted_features = Vec::new();
    let mut l3_rule_ids = std::collections::HashSet::new();

    if let Some((contract, _)) = &contract_opt {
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

        features = contract.features.clone();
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

    // L2 rules from local INDEX.md metadata (upgrade to L3 if linked to contract check/fitness)
    for r in &meta.rules {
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

    Ok(EffectiveRulesReport {
        project_id: proj.id.clone(),
        project_name: proj.name.clone(),
        repo_dir: repo_dir.display().to_string(),
        git,
        contract_present: contract_opt.is_some(),
        ratchet,
        pending_overrides: pending,
        effective_rules,
        candidate_rules: meta.candidate_rules,
        features,
        impacted_features,
        hardening_suggestions: suggestions,
        latest_verify_passed: latest_verify.as_ref().map(|v| v.passed),
        latest_verify_at: latest_verify.map(|v| v.timestamp),
    })
}

#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct Decision {
    pub at: chrono::DateTime<Utc>,
    #[serde(flatten)]
    pub action: RuleAction,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub(crate) enum RuleAction {
    Approve { rule: LongTermRule, retired: Vec<RetiredRule> },
    Reject { candidate: CandidateRule },
    Revoke { retired: RetiredRule },
    Replace { retired: RetiredRule, rule: LongTermRule },
    Reinstate { rule: LongTermRule },
}

impl RuleAction {
    pub(crate) fn record(self, store: &ProjectStore) -> Result<()> {
        let decision = Decision { at: Utc::now(), action: self };
        let source = match &decision.action {
            Self::Approve { rule, .. } | Self::Replace { rule, .. } | Self::Reinstate { rule } => {
                &rule.source_ref
            }
            Self::Reject { candidate } => &candidate.source_ref,
            Self::Revoke { retired } => &retired.source_ref,
        };
        let line = format!("- [DECISION] {}", serde_json::to_string(&decision)?);
        if let Some((path, _)) = parse_source_ref_blocks(source) {
            if store.root.join(&path).try_exists()? {
                return store.append_session_records(&path, &line);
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

pub fn review_candidate_rule(
    cfg: &TbrainConfig,
    project_id: &str,
    repo_override: Option<&Path>,
    candidate_id: &str,
    approve: bool,
) -> Result<()> {
    let (project, _) = resolve_project_and_repo(cfg, project_id, repo_override)?;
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
        for (p, status) in report.pending_overrides.iter().zip(pending_statuses(&report.pending_overrides)) {
            let label = match status.superseded_by {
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
