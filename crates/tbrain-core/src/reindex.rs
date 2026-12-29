//! Recover missing sessions and replay rule decisions from Markdown.
use crate::rules::{apply_decision, Decision, RuleAction};
use crate::storage::{is_default_session_title, read_and_parse_session_light, Damage, IndexMeta, ProjectStore};
use anyhow::{Context, Result};
use chrono::Utc;
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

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

/// `meta`, all that is left of the stored index, completed from the sessions. Never fails because
/// of one damaged file: the user's next message must still be stored and the other rules shown.
/// What could not be read is listed in `damaged`.
pub(crate) fn rebuild(store: &ProjectStore, mut meta: IndexMeta) -> Result<IndexMeta> {
    let mut report = Report { mode: Mode::Write, decisions: vec![], differences: vec![], backups: vec![] };
    let decisions = scan(store, &mut meta, &mut report, true)?;
    let known = seed_lost_retirements(&meta, &decisions);
    project(&decisions, known, &mut meta, &mut report);
    Ok(meta)
}

fn seed_lost_retirements(meta: &IndexMeta, decisions: &[Decision]) -> IndexMeta {
    // Seed only lost retirements. Preloading a recorded replacement would skip the old
    // version and its repeats, which 2.7 did not copy into the replacement.
    let recorded: BTreeSet<_> = decisions.iter().filter_map(|d| match &d.action {
        RuleAction::Replace { retired, .. } | RuleAction::Revoke { retired } =>
            Some((&retired.id, retired.version, &retired.retired_at)),
        _ => None,
    }).collect();
    let retired_rules = meta.retired_rules.iter()
        .filter(|r| !recorded.contains(&(&r.id, r.version, &r.retired_at))).cloned().collect();
    IndexMeta { retired_rules, ..Default::default() }
}

/// Every session file on disk, in or out of the index. `lenient` passes over folders that cannot
/// be listed.
pub(crate) fn session_files(store: &ProjectStore, lenient: bool) -> Result<Vec<PathBuf>> {
    fn visit(dir: &Path, lenient: bool, out: &mut Vec<PathBuf>) -> Result<()> {
        let entries = match fs::read_dir(dir) {
            Err(_) if lenient => return Ok(()),
            entries => entries?,
        };
        for entry in entries {
            let entry = entry?;
            let kind = entry.file_type()?;
            if kind.is_dir() && !entry.file_name().to_string_lossy().starts_with(['_', '.']) {
                visit(&entry.path(), lenient, out)?;
            } else if kind.is_file() && entry.path().extension().is_some_and(|ext| ext == "md") {
                out.push(entry.path());
            }
        }
        Ok(())
    }
    let mut files = Vec::new();
    let sessions = store.root.join("sessions");
    if sessions.try_exists()? {
        visit(&sessions, lenient, &mut files)?;
    }
    Ok(files)
}

/// Collect decisions in replay order and recover missing sessions in the same pass. `lenient`
/// lists what cannot be read in `meta.damaged` instead of failing.
fn scan(store: &ProjectStore, meta: &mut IndexMeta, report: &mut Report, lenient: bool) -> Result<Vec<Decision>> {
    let mut damaged = Vec::new();
    let mut decisions: Vec<Decision> = Vec::new();
    let mut read_lines = |file: &str, lines: &mut dyn Iterator<Item = &str>, damaged: &mut Vec<Damage>| -> Result<()> {
        for json in lines.filter_map(|line| line.strip_prefix("- [DECISION] ")) {
            match serde_json::from_str(json) {
                Ok(decision) => decisions.push(decision),
                Err(_) if lenient => damaged.push(Damage { file: file.into(), rules: rule_ids(json), whole_file: false }),
                Err(err) => return Err(err).with_context(|| file.to_string()),
            }
        }
        Ok(())
    };
    let mut indexed: BTreeMap<_, _> = meta.sessions.iter().enumerate()
        .map(|(i, s)| (s.session_id.clone(), (s.raw_rel_path.replace('\\', "/"), i))).collect();
    for path in session_files(store, lenient)? {
        let file = path.strip_prefix(&store.root)?.to_string_lossy().replace('\\', "/");
        let session = match read_and_parse_session_light(&path) {
            Err(_) if lenient => {
                damaged.push(Damage { file, rules: Vec::new(), whole_file: true });
                continue;
            }
            session => session.with_context(|| file.clone())?,
        };
        // Without an ID of its own a session cannot be listed: a copy, or a header edited away.
        let known = indexed.get_mut(&session.session_id);
        let duplicate = known.as_ref().is_some_and(|(other, _)| {
            *other != file && store.root.join(other).is_file()
        });
        if session.session_id.is_empty() || duplicate {
            damaged.push(Damage { file, rules: Vec::new(), whole_file: true });
            continue;
        }
        read_lines(&file, &mut session.change_lines.iter().map(String::as_str), &mut damaged)?;
        if let Some((indexed_path, i)) = known {
            let entry = &mut meta.sessions[*i];
            if *indexed_path != file {
                report.differences.push(format!("会话文件已挪动 {}", session.session_id));
                indexed_path.clone_from(&file);
                entry.raw_rel_path = file;
            }
            if is_default_session_title(&entry.title) && !is_default_session_title(&session.title) {
                report.differences.push(format!("索引缺少会话标题 {}", session.session_id));
                entry.title = session.title;
            }
        } else {
            indexed.insert(session.session_id.clone(), (file.clone(), meta.sessions.len()));
            report.differences.push(format!("索引缺少会话 {}", session.session_id));
            meta.sessions.push(session.index_entry(file));
        }
    }
    let damaged_files: BTreeSet<_> = damaged.iter()
        .filter(|d| d.whole_file).map(|d| d.file.as_str()).collect();
    meta.sessions.retain(|s| {
        if !damaged_files.is_empty() && damaged_files.contains(s.raw_rel_path.replace('\\', "/").as_str()) {
            report.differences.push(format!("会话文件无法索引 {}", s.session_id));
            return false;
        }
        let kept = store.root.join(&s.raw_rel_path).is_file();
        if !kept {
            report.differences.push(format!("会话文件已不在 {}", s.session_id));
        }
        kept
    });
    report.differences.sort();
    let extra = store.root.join("decisions.md");
    if extra.try_exists()? {
        let raw = fs::read(&extra)?;
        read_lines("decisions.md", &mut String::from_utf8_lossy(&raw).lines(), &mut damaged)?;
    }
    decisions.sort_by_key(|d| d.at);
    // 2.7.1 numbered from R1 again after losing its index: two rules, one ID, one of them hidden.
    let mut added: BTreeMap<&str, &str> = BTreeMap::new();
    for d in &decisions {
        let RuleAction::Add { rule } = &d.action else { continue };
        if added.insert(&rule.id, &rule.source_ref).is_some_and(|first| first != rule.source_ref) {
            let file = rule.source_ref.split('#').next().unwrap_or_default().to_string();
            damaged.push(Damage { file, rules: vec![rule.id.clone()], whole_file: false });
        }
    }
    if meta.damaged != damaged {
        report.differences.push("索引记录的损坏文件不一致".into());
        meta.damaged = damaged;
    }
    Ok(decisions)
}

/// Rule IDs quoted in a decision line that no longer parses.
fn rule_ids(line: &str) -> Vec<String> {
    let id = |part: &&str| part.strip_prefix('R').is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()));
    line.split('"').filter(id).map(str::to_string).collect::<BTreeSet<_>>().into_iter().collect()
}

/// Replays `decisions` with the same function runtime writes use and corrects `meta`.
/// Rules that no decision mentions are left as they are. `rebuilt` starts with what is known
/// besides the decisions: retirements the index still lists when their record is lost.
fn project(decisions: &[Decision], mut rebuilt: IndexMeta, meta: &mut IndexMeta, report: &mut Report) {
    let mut touched = BTreeSet::<&str>::new();
    for d in decisions {
        let (action, id) = match &d.action {
            RuleAction::Add { rule } => ("add", rule.id.as_str()),
            RuleAction::Replace { rule, .. } => ("replace", rule.id.as_str()),
            RuleAction::Revoke { retired } => ("revoke", retired.id.as_str()),
            RuleAction::Repeat { id, .. } => {
                // A legacy rule can have repeats but no add decision to replay.
                if !touched.contains(id.as_str()) {
                    rebuilt.rules.extend(meta.rules.iter().find(|r| r.id == *id).cloned());
                }
                ("repeat", id.as_str())
            }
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
    let meta_path = store.index_meta_path();
    let mut meta: IndexMeta = if meta_path.try_exists()? {
        let mut loaded: IndexMeta =
            serde_json::from_slice(&fs::read(&meta_path)?).context("index_meta.json")?;
        if let Ok((sz, mt)) = crate::segidx::file_stat(&meta_path) {
            crate::segidx::overlay_pending_sessions(store, &mut loaded, sz, mt);
        }
        loaded
    } else {
        IndexMeta::default()
    };
    let decisions = scan(store, &mut meta, &mut report, false)?;
    let known = seed_lost_retirements(&meta, &decisions);
    project(&decisions, known, &mut meta, &mut report);
    if store.stale_path().try_exists()? {
        report.differences.push("索引更新未完成".into());
    }
    let segidx_dir = store.segidx_dir();
    let segidx_exists = segidx_dir.join("manifest_a.bin").exists()
        || segidx_dir.join("manifest_b.bin").exists();
    let segidx_corrupt =
        segidx_exists && crate::segidx::SegIdxEngine::verify_integrity(&segidx_dir).is_err();
    if segidx_corrupt {
        report.differences.push("段索引校验失败".into());
    }
    let missing = !store.index_path().try_exists()? || !store.index_meta_path().try_exists()?;
    let pending = crate::segidx::has_pending_sessions(store);
    let can_rebuild = !decisions.is_empty() || !meta.sessions.is_empty();
    if mode == Mode::Write && (!report.differences.is_empty() || pending || (missing && can_rebuild))
    {
        for path in ["INDEX.md", "state/index_meta.json"] {
            if store.root.join(path).try_exists()? {
                backup(store, path, &mut report)?;
            }
        }
        store.write_index_and_meta(&meta)?;
        if !meta.sessions.is_empty() {
            let _ = crate::segidx::SegIdxEngine::rebuild_store(store);
            let _ = crate::segidx::save_rules_snapshot(store, &meta);
        }
    } else if mode == Mode::Write && (!segidx_exists || segidx_corrupt) && !meta.sessions.is_empty()
    {
        // Build or repair derived `state/segidx/` cleanly without rewriting unchanged INDEX.md.
        let _ = crate::segidx::SegIdxEngine::rebuild_store(store);
        let _ = crate::segidx::save_rules_snapshot(store, &meta);
    }
    Ok(report)
}
