//! Rebuild only the projections for which the raw Markdown has evidence.
use crate::rules::{Decision, RuleAction};
use crate::storage::{
    parse_change_line, parse_flexible_timestamp, read_and_parse_session, IndexMeta, LongTermRule,
    PendingChange, ProjectStore, RetiredRule,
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
    pub migrated: usize,
    pub backups: Vec<String>,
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
        pending_json_ok: bool,
        report: &mut Report,
    ) -> Result<()> {
        let mut by_path = BTreeMap::<String, Vec<String>>::new();
        // Legacy libraries: older versions removed merged/withdrawn changes from pending.json
        // without leaving a status record in Markdown. When pending.json is readable, it is the
        // authority for those: a PENDING line it no longer lists was already resolved.
        if pending_json_ok {
            let listed: BTreeSet<&str> = old.iter().map(|p| p.id.as_str()).collect();
            let at = Utc::now().to_rfc3339();
            for p in self.pending.values().filter(|p| !listed.contains(p.id.as_str())) {
                by_path
                    .entry(p.session_rel_path.clone())
                    .or_default()
                    .push(format!("- [MERGED | {} | {at}] 旧版已处理（迁移补录）", p.id));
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
                created_at: (p.created_at == p.user_timestamp && p.created_at != item.created_at)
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
                    .differences
                    .push(format!("pending.json 重复 ID {id}"));
            }
            let Some(expected) = self.pending.get(&id) else {
                report
                    .differences
                    .push(format!("仅 pending.json 待合并 {id}"));
                continue;
            };
            item.created_at.clone_from(&expected.created_at);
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
                        report.differences.push(format!(
                            "{id}.{key} pending.json={} Markdown={}",
                            before[key], after[key]
                        ));
                    }
                }
            }
        }
        for id in self.pending.keys().filter(|id| !seen.contains(*id)) {
            report.differences.push(format!("仅 Markdown 待合并 {id}"));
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

        // Fold the history first: an approval can itself be replaced or revoked.
        let mut active = BTreeMap::<&str, Option<&LongTermRule>>::new();
        let mut retired = Vec::<&RetiredRule>::new();
        for d in &self.decisions {
            let (action, id, removed, added) = match &d.action {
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
            for r in removed {
                active.insert(&r.id, None);
                retired.push(r);
            }
            if let Some(rule) = added {
                active.insert(&rule.id, Some(rule));
            }
        }
        for (id, rule) in active {
            let mut found = meta.rules.iter().filter(|r| r.id == id);
            if found.next() != rule || found.next().is_some() {
                report.differences.push(format!("索引生效规则不一致 {id}"));
                meta.rules.retain(|r| r.id != id);
                meta.rules.extend(rule.cloned());
            }
        }
        for r in retired {
            let existing = meta
                .retired_rules
                .iter_mut()
                .find(|old| old.id == r.id && old.retired_at == r.retired_at);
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

/// `force` lets `--write` overwrite a readable pending.json that still differs from Markdown.
pub fn reindex_with(store: &ProjectStore, mode: Mode, force: bool) -> Result<Report> {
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
        md.migrate(store, &old, pending_json_ok, &mut report)?;
    }
    md.compare_pending(old, &mut report);
    // A readable pending.json may hold facts Markdown lacks (legacy supersedes, or changes that
    // an old version resolved without a status record). Overwriting it would silently lose them.
    if mode == Mode::Write && pending_json_ok && !force && !report.differences.is_empty() {
        bail!(
            "pending.json 与 Markdown 有 {} 处差异，直接写回会丢失 pending.json 独有的信息。请先运行 `tbrain reindex --migrate` 把它们补录进 Markdown，--check 无差异后再 --write；确认要以 Markdown 为准覆盖时加 --force（仍会备份）。",
            report.differences.len()
        );
    }
    let pending_diffs = report.differences.len();
    md.project(&mut meta, &mut report);
    if mode == Mode::Write {
        if store.pending_path().try_exists()? {
            backup(store, "pending.json", &mut report)?;
        }
        store.save_pending(&mut md.pending.into_values().collect())?;
        if report.differences.len() != pending_diffs
            || (!md.decisions.is_empty()
                && (!store.index_path().try_exists()? || !store.index_meta_path().try_exists()?))
        {
            store.write_index_and_meta(&meta)?;
        }
    }
    Ok(report)
}
