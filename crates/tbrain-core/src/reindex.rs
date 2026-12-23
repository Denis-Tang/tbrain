//! Recover missing sessions and replay rule decisions from Markdown.
use crate::rules::{apply_decision, Decision, RuleAction};
use crate::storage::{read_and_parse_session, IndexMeta, ProjectStore};
use anyhow::{Context, Result};
use chrono::Utc;
use serde::Serialize;
use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

#[derive(Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    Check,
    Write,
}

#[derive(Serialize)]
pub struct Report {
    pub mode: Mode,
    pub decisions: Vec<String>,
    pub differences: Vec<String>,
    pub backups: Vec<String>,
}

/// The index computed from the sessions alone, for when the stored one is lost or unreadable.
/// Never fails because of one damaged file: the user's next message must still be stored and the
/// other rules shown.
pub(crate) fn rebuild(store: &ProjectStore) -> Result<IndexMeta> {
    let mut meta = IndexMeta::default();
    let mut report = Report { mode: Mode::Write, decisions: vec![], differences: vec![], backups: vec![] };
    let decisions = scan(store, &mut meta, &mut report, true)?;
    project(&decisions, &mut meta, &mut report);
    Ok(meta)
}

/// Collect decisions in replay order and recover missing sessions in the same pass. `lenient`
/// skips what cannot be read instead of naming it in an error.
fn scan(store: &ProjectStore, meta: &mut IndexMeta, report: &mut Report, lenient: bool) -> Result<Vec<Decision>> {
    fn visit(dir: &Path, on_file: &mut impl FnMut(&Path) -> Result<()>) -> Result<()> {
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            let path = entry.path();
            let kind = entry.file_type()?;
            if kind.is_dir() && !entry.file_name().to_string_lossy().starts_with(['_', '.']) {
                visit(&path, on_file)?;
            } else if kind.is_file() && path.extension().is_some_and(|ext| ext == "md") {
                on_file(&path)?;
            }
        }
        Ok(())
    }
    let push = |line: &str, out: &mut Vec<Decision>| -> Result<()> {
        if let Some(json) = line.strip_prefix("- [DECISION] ") {
            match serde_json::from_str(json) {
                Ok(decision) => out.push(decision),
                Err(_) if lenient => {}
                Err(err) => return Err(err.into()),
            }
        }
        Ok(())
    };
    let mut decisions = Vec::new();
    let sessions = store.root.join("sessions");
    if sessions.try_exists()? {
        let mut indexed: BTreeSet<_> = meta.sessions.iter().map(|s| s.session_id.clone()).collect();
        visit(&sessions, &mut |path| {
            let session = match read_and_parse_session(path) {
                Err(_) if lenient => return Ok(()),
                session => session?,
            };
            for line in &session.change_lines {
                push(line, &mut decisions).with_context(|| path.display().to_string())?;
            }
            if session.session_id.is_empty() || !indexed.insert(session.session_id.clone()) {
                return Ok(());
            }
            report.differences.push(format!("索引缺少会话 {}", session.session_id));
            if report.mode == Mode::Write {
                let relative = path.strip_prefix(&store.root)?.to_string_lossy().replace('\\', "/");
                meta.sessions.push(session.index_entry(relative));
            }
            Ok(())
        })?;
        report.differences.sort();
    }
    let extra = store.root.join("decisions.md");
    if extra.try_exists()? {
        for line in fs::read_to_string(&extra)?.lines() {
            push(line, &mut decisions).context("decisions.md")?;
        }
    }
    decisions.sort_by_key(|d| d.at);
    Ok(decisions)
}

/// Replays `decisions` with the same function runtime writes use and corrects `meta`.
/// Rules that no decision mentions are left as they are.
fn project(decisions: &[Decision], meta: &mut IndexMeta, report: &mut Report) {
    let mut rebuilt = IndexMeta::default();
    let mut touched = BTreeSet::<&str>::new();
    for d in decisions {
        let (action, id) = match &d.action {
            RuleAction::Add { rule } => ("add", rule.id.as_str()),
            RuleAction::Replace { rule, .. } => ("replace", rule.id.as_str()),
            RuleAction::Revoke { retired } => ("revoke", retired.id.as_str()),
            RuleAction::Repeat { id, .. } => ("repeat", id.as_str()),
        };
        touched.insert(id);
        apply_decision(&mut rebuilt, d);
        report.decisions.push(format!("{action} {id}"));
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
            report.differences.push(format!("索引退役记录不一致 {}", r.id));
            match existing {
                Some(old) => old.clone_from(r),
                None => meta.retired_rules.push(r.clone()),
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

/// `Check` only compares; `Write` backs up and rewrites the index when it differs or is missing.
pub fn reindex(store: &ProjectStore, mode: Mode) -> Result<Report> {
    let _guard = if mode == Mode::Write { Some(store.lock()?) } else { None };
    let mut report = Report { mode, decisions: vec![], differences: vec![], backups: vec![] };
    // An unreadable index is replaced on the next write; here it is reported.
    let mut meta: IndexMeta = if store.index_meta_path().try_exists()? {
        serde_json::from_slice(&fs::read(store.index_meta_path())?).context("index_meta.json")?
    } else {
        IndexMeta::default()
    };
    let decisions = scan(store, &mut meta, &mut report, false)?;
    project(&decisions, &mut meta, &mut report);
    let missing = !store.index_path().try_exists()? || !store.index_meta_path().try_exists()?;
    let can_rebuild = !decisions.is_empty() || !meta.sessions.is_empty();
    if mode == Mode::Write && (!report.differences.is_empty() || missing && can_rebuild) {
        for path in ["INDEX.md", "state/index_meta.json"] {
            if store.root.join(path).try_exists()? {
                backup(store, path, &mut report)?;
            }
        }
        store.write_index_and_meta(&meta)?;
    }
    Ok(report)
}
