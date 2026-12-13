//! Rebuild only the projections for which the raw Markdown has evidence.
use crate::rules::{apply_decision, Decision, RuleAction};
use crate::storage::{
    parse_change_line, parse_flexible_timestamp, read_and_parse_session, IndexMeta, PendingChange,
    ProjectStore,
};
use anyhow::{bail, Context, Result};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

#[derive(Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    Check,
    Write,
    Migrate,
}

#[derive(Serialize)]
pub struct Report {
    pub mode: Mode,
    pub pending_count: usize,
    pub decisions: Vec<String>,
    pub differences: Vec<String>,
    pub lossy_differences: Vec<String>,
    pub additive_differences: Vec<String>,
    pub migrated: usize,
    pub backups: Vec<String>,
}

impl Report {
    /// Index and parse diagnostics precede the two pending groups in the combined report.
    pub fn other_differences(&self) -> &[String] {
        let pending = self.lossy_differences.len() + self.additive_differences.len();
        &self.differences[..self.differences.len() - pending]
    }
}

#[derive(Default)]
struct Markdown {
    pending: BTreeMap<String, PendingChange>,
    inactive: BTreeSet<String>,
    decisions: Vec<Decision>,
}

#[derive(Serialize, Deserialize)]
struct Supplement {
    #[serde(skip_serializing_if = "Option::is_none")]
    supersedes: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    target_rule: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    note: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    created_at: Option<String>,
}

impl Markdown {
    fn scan(store: &ProjectStore) -> Result<Self> {
        let mut md = Self::default();
        let sessions = store.root.join("sessions");
        if sessions.try_exists()? {
            md.visit(store, &sessions)?;
        }
        let path = store.root.join("decisions.md");
        if path.try_exists()? {
            for line in fs::read_to_string(&path)?.lines() {
                md.decision(line).context("decisions.md")?;
            }
        }
        md.decisions.sort_by_key(|d| d.at);
        Ok(md)
    }

    fn decision(&mut self, line: &str) -> Result<()> {
        if let Some(json) = line.strip_prefix("- [DECISION] ") {
            self.decisions.push(serde_json::from_str(json)?);
        }
        Ok(())
    }

    fn visit(&mut self, store: &ProjectStore, dir: &Path) -> Result<()> {
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            let path = entry.path();
            let kind = entry.file_type()?;
            if kind.is_dir() {
                if !entry.file_name().to_string_lossy().starts_with(['_', '.']) {
                    self.visit(store, &path)?;
                }
            } else if kind.is_file() && path.extension().is_some_and(|ext| ext == "md") {
                let rel = path
                    .strip_prefix(&store.root)?
                    .to_string_lossy()
                    .replace('\\', "/");
                let session = read_and_parse_session(&path)?;
                if session.session_id.is_empty() && !session.change_lines.is_empty() {
                    bail!("{rel} 缺少 session_id");
                }
                for line in session.change_lines {
                    self.line(&line, &session.session_id, &rel)
                        .with_context(|| rel.clone())?;
                }
            }
        }
        Ok(())
    }

    fn line(&mut self, line: &str, session: &str, path: &str) -> Result<()> {
        if line.starts_with("- [PENDING |") {
            let change = parse_change_line(line, session, path)?;
            if self.pending.insert(change.id.clone(), change).is_some() {
                bail!("重复变更 ID");
            }
        } else if let Some(rest) = line.strip_prefix("- [SUPPLEMENT | ") {
            let (id, json) = rest.split_once("] ").context("补充记录格式错误")?;
            let p = self
                .pending
                .get_mut(id)
                .filter(|p| p.session_rel_path == path)
                .context("补充记录缺少对应的变更行")?;
            let extra: Supplement = serde_json::from_str(json)?;
            p.supersedes = p.supersedes.take().or(extra.supersedes);
            p.target_rule = p.target_rule.take().or(extra.target_rule);
            p.note = p.note.take().or(extra.note);
            if let Some(time) = extra.created_at {
                p.created_at = time;
            }
        } else if let Some(("- [MERGED" | "- [WITHDRAWN" | "- [SUPERSEDED", rest)) =
            line.split_once(" | ")
        {
            let (id, _) = rest.split_once(" | ").context("状态记录格式错误")?;
            if self
                .pending
                .get(id)
                .is_some_and(|p| p.session_rel_path == path)
            {
                let p = self.pending.remove(id).unwrap();
                if line.ends_with(" | 来源失效") {
                    self.inactive.insert(p.source_ref());
                }
            }
        } else {
            self.decision(line)?;
        }
        Ok(())
    }

    fn migrate(
        &mut self,
        store: &ProjectStore,
        old: &[PendingChange],
        resolve_legacy: Option<&[String]>,
        report: &mut Report,
    ) -> Result<()> {
        let mut by_path = BTreeMap::<String, Vec<String>>::new();
        // A crash between flag's Markdown and JSON writes looks like a legacy resolution.
        if let Some(ids) = resolve_legacy {
            let listed: BTreeSet<&str> = old.iter().map(|p| p.id.as_str()).collect();
            let at = Utc::now().to_rfc3339();
            for p in self.pending.values() {
                if listed.contains(p.id.as_str()) || (!ids.is_empty() && !ids.contains(&p.id)) {
                    continue;
                }
                by_path
                    .entry(p.session_rel_path.clone())
                    .or_default()
                    .push(format!(
                        "- [MERGED | {} | {at}] 旧版已处理（按用户确认补录）",
                        p.id
                    ));
            }
        }
        for item in old {
            let Some(p) = self.pending.get(&item.id) else {
                continue;
            };
            if p.session_id != item.session_id
                || p.session_rel_path != item.session_rel_path.replace('\\', "/")
            {
                continue;
            }
            let extra = Supplement {
                supersedes: item.supersedes.clone().filter(|_| p.supersedes.is_none()),
                target_rule: item.target_rule.clone().filter(|_| p.target_rule.is_none()),
                note: item.note.clone().filter(|_| p.note.is_none()),
                created_at: (!item.created_at.is_empty()
                    && p.created_at == p.user_timestamp
                    && p.created_at != item.created_at)
                    .then(|| item.created_at.clone()),
            };
            let json = serde_json::to_string(&extra)?;
            if json != "{}" {
                by_path
                    .entry(p.session_rel_path.clone())
                    .or_default()
                    .push(format!("- [SUPPLEMENT | {}] {json}", p.id));
            }
        }
        for (path, lines) in by_path {
            backup(store, &path, report)?;
            store.append_session_records(&path, &lines.join("\n"))?;
            report.migrated += lines.len();
        }
        if report.migrated > 0 {
            *self = Self::scan(store)?;
        }
        Ok(())
    }

    fn compare_pending(&self, old: Vec<PendingChange>, report: &mut Report) {
        let mut seen = BTreeSet::new();
        for mut item in old {
            let id = item.id.clone();
            if !seen.insert(id.clone()) {
                report
                    .lossy_differences
                    .push(format!("pending.json 重复 ID {id}"));
            }
            let Some(expected) = self.pending.get(&id) else {
                report
                    .lossy_differences
                    .push(format!("仅 pending.json 待合并 {id}"));
                continue;
            };
            item.session_rel_path = item.session_rel_path.replace('\\', "/");
            if item.user_timestamp != expected.user_timestamp
                && parse_flexible_timestamp(&item.user_timestamp)
                    .is_some_and(|t| Some(t) == parse_flexible_timestamp(&expected.user_timestamp))
            {
                item.user_timestamp.clone_from(&expected.user_timestamp);
            }
            if &item != expected {
                let before = serde_json::json!(item);
                let after = serde_json::json!(expected);
                for key in before
                    .as_object()
                    .unwrap()
                    .keys()
                    .chain(after.as_object().unwrap().keys())
                    .collect::<BTreeSet<_>>()
                {
                    if before[key] != after[key] {
                        // A missing optional field (including omitted supersedes) indexes as null.
                        let changes = if before[key].is_null() || before[key] == "" {
                            &mut report.additive_differences
                        } else {
                            &mut report.lossy_differences
                        };
                        changes.push(format!(
                            "{id}.{key} pending.json={} Markdown={}",
                            before[key], after[key]
                        ));
                    }
                }
            }
        }
        for id in self.pending.keys().filter(|id| !seen.contains(*id)) {
            report.lossy_differences.push(format!(
                "歧义：仅 Markdown 待合并（可能是旧版已处理，也可能是写入中断） {id}"
            ));
        }
    }

    fn project(&self, meta: &mut IndexMeta, report: &mut Report) {
        for source in self.inactive.difference(&meta.inactive_rule_sources) {
            report
                .differences
                .push(format!("索引缺少失效来源 {source}"));
        }
        meta.inactive_rule_sources
            .extend(self.inactive.iter().cloned());

        // Replay with the same function runtime writes use. Rules no decision mentions
        // (written before decisions existed) are left as they are.
        let mut rebuilt = IndexMeta::default();
        let mut touched = BTreeSet::<&str>::new();
        for d in &self.decisions {
            let (action, id, removed, added) = match &d.action {
                RuleAction::Add { rule } => ("add", &rule.id, &[][..], Some(rule)),
                RuleAction::Approve { rule, retired } => {
                    ("approve", &rule.id, retired.as_slice(), Some(rule))
                }
                RuleAction::Reject { candidate } => ("reject", &candidate.id, &[][..], None),
                RuleAction::Reinstate { rule } => ("reinstate", &rule.id, &[][..], Some(rule)),
                RuleAction::Revoke { retired } => {
                    ("revoke", &retired.id, std::slice::from_ref(retired), None)
                }
                RuleAction::Replace { retired, rule } => (
                    "replace",
                    &rule.id,
                    std::slice::from_ref(retired),
                    Some(rule),
                ),
            };
            touched.extend(removed.iter().map(|r| r.id.as_str()));
            touched.extend(added.map(|r| r.id.as_str()));
            apply_decision(&mut rebuilt, d);
            report.decisions.push(format!("{action} {id}"));
            if matches!(
                d.action,
                RuleAction::Approve { .. } | RuleAction::Reject { .. }
            ) {
                meta.candidate_rules.retain(|c| {
                    if c.id != *id
                        || parse_flexible_timestamp(&c.created_at).is_some_and(|t| t > d.at)
                    {
                        return true;
                    }
                    report.differences.push(format!("索引仍有已审批候选 {id}"));
                    false
                });
            }
        }
        // Replay order, so a rebuilt index lists rules exactly as runtime writes left them.
        let order = rebuilt.rules.iter().map(|r| r.id.as_str())
            .chain(touched.iter().copied().filter(|id| !rebuilt.rules.iter().any(|r| r.id == *id)));
        for id in order.collect::<Vec<_>>() {
            let rule = rebuilt.rules.iter().find(|r| r.id == id);
            let mut found = meta.rules.iter().filter(|r| r.id == id);
            if found.next() != rule || found.next().is_some() {
                report.differences.push(format!("索引生效规则不一致 {id}"));
                meta.rules.retain(|r| r.id != id);
                meta.rules.extend(rule.cloned());
            }
        }
        for r in &rebuilt.retired_rules {
            let existing = meta.retired_rules.iter_mut().find(|old| {
                old.id == r.id && old.version == r.version && old.retired_at == r.retired_at
            });
            if existing.as_deref() != Some(r) {
                report
                    .differences
                    .push(format!("索引退役记录不一致 {}", r.id));
                match existing {
                    Some(old) => old.clone_from(r),
                    None => meta.retired_rules.push(r.clone()),
                }
            }
        }
    }
}

fn backup(store: &ProjectStore, relative: &str, report: &mut Report) -> Result<()> {
    let name = format!("{relative}.bak-{}", Utc::now().format("%Y%m%dT%H%M%S%fZ"));
    fs::copy(store.root.join(relative), store.root.join(&name))?;
    report.backups.push(name);
    Ok(())
}

pub fn reindex(store: &ProjectStore, mode: Mode) -> Result<Report> {
    reindex_with(store, mode, false)
}

/// `force` permits lossy writes after backup.
pub fn reindex_with(store: &ProjectStore, mode: Mode, force: bool) -> Result<Report> {
    reindex_with_resolution(store, mode, force, None)
}

/// Only an explicit `--resolve-legacy` supplies IDs. An empty slice confirms all ambiguous IDs.
pub fn reindex_with_resolution(
    store: &ProjectStore,
    mode: Mode,
    force: bool,
    resolve_legacy: Option<&[String]>,
) -> Result<Report> {
    if resolve_legacy.is_some() && mode != Mode::Migrate {
        bail!("--resolve-legacy 仅可与 --migrate 同用");
    }
    let _guard = if mode == Mode::Check {
        None
    } else {
        Some(store.lock()?)
    };
    let mut md = Markdown::scan(store)?;
    let mut report = Report {
        mode,
        pending_count: md.pending.len(),
        decisions: vec![],
        differences: vec![],
        lossy_differences: vec![],
        additive_differences: vec![],
        migrated: 0,
        backups: vec![],
    };
    // Normal readers tolerate invalid JSON. Never silently interpret it as empty here.
    let mut pending_json_ok = false;
    let old = if store.pending_path().try_exists()? {
        let bytes = fs::read(store.pending_path())?;
        match serde_json::from_slice(&bytes) {
            Ok(items) => {
                pending_json_ok = true;
                items
            }
            Err(err) if mode == Mode::Write => {
                report
                    .differences
                    .push(format!("pending.json 无法解析 {err}"));
                vec![]
            }
            Err(err) => return Err(err).context("pending.json"),
        }
    } else {
        vec![]
    };
    let mut meta: IndexMeta = if store.index_meta_path().try_exists()? {
        serde_json::from_slice(&fs::read(store.index_meta_path())?).context("index_meta.json")?
    } else {
        IndexMeta::default()
    };
    if mode == Mode::Migrate {
        if resolve_legacy.is_some() && !pending_json_ok {
            bail!("缺少 pending.json，无法确认旧版已处理的变更");
        }
        md.migrate(store, &old, resolve_legacy, &mut report)?;
        report.pending_count = md.pending.len();
    }
    md.compare_pending(old, &mut report);
    if mode == Mode::Write && pending_json_ok && !force && !report.lossy_differences.is_empty() {
        bail!(
            "存在 {} 处有损差异，已拒绝写回。请用 --check 核对，--migrate 可补录缺失字段。仅对确认已处理的歧义项使用 --migrate --resolve-legacy <chg_id,...>。确认以 Markdown 为准时用 --write --force（仍会备份）。",
            report.lossy_differences.len()
        );
    }
    let before_projection = report.differences.len();
    md.project(&mut meta, &mut report);
    if mode == Mode::Write {
        let write_index = report.differences.len() != before_projection
            || (!md.decisions.is_empty()
                && (!store.index_path().try_exists()? || !store.index_meta_path().try_exists()?));
        if store.pending_path().try_exists()? {
            backup(store, "pending.json", &mut report)?;
        }
        if write_index {
            for path in ["INDEX.md", "state/index_meta.json"] {
                if store.root.join(path).try_exists()? {
                    backup(store, path, &mut report)?;
                }
            }
        }
        store.save_pending(&mut md.pending.into_values().collect())?;
        if write_index {
            store.write_index_and_meta(&meta)?;
        }
    }
    report
        .differences
        .extend_from_slice(&report.lossy_differences);
    report
        .differences
        .extend_from_slice(&report.additive_differences);
    Ok(report)
}
