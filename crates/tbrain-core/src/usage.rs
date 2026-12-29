use crate::config::app_home;
use crate::role::{classify_ancestors, AgentRole};
use chrono::{DateTime, Duration, Local};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fmt;
use std::fs::{self, OpenOptions};
use std::io::{self, BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::time::Instant;

fn usage_dir() -> PathBuf {
    app_home().join("usage")
}

// Batch reads expose only a rendered error. Never return any part of that text.
pub fn message_kind(message: &str) -> &'static str {
    if message.starts_with("未找到项目:")
        || message.starts_with("找不到")
        || message.starts_with("记忆文件不存在:")
        || message.starts_with("指定版本与角色中找不到块:")
        || message.starts_with("指定角色中找不到块:")
    {
        "not_found"
    } else if message.starts_with("无效的")
        || message.starts_with("查询必须")
        || message.starts_with("日期应为")
        || message == "since 晚于 until"
    {
        "invalid_args"
    } else {
        "other"
    }
}

fn classify_error(error: &anyhow::Error) -> &'static str {
    if let Some(e) = error.downcast_ref::<io::Error>() {
        match e.kind() {
            io::ErrorKind::NotFound => "not_found",
            io::ErrorKind::InvalidInput => "invalid_args",
            _ => "io",
        }
    } else if error.is::<chrono::ParseError>() || error.is::<serde_json::Error>() {
        "invalid_args"
    } else {
        message_kind(&error.to_string())
    }
}

#[derive(Serialize)]
pub struct Usage {
    ts: String,
    command: &'static str,
    pub project: Option<String>,
    role: &'static str,
    caller: Option<String>,
    pub n_hits: Option<usize>,
    pub total_matching: Option<usize>,
    pub out_chars: usize,
    duration_ms: u128,
    pub error_kind: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub event: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub injected_chars: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub push_recall: Option<bool>,
    #[serde(skip)]
    started: Instant,
    #[serde(skip)]
    enabled: bool,
}

impl Usage {
    pub fn start(command: &'static str) -> Self {
        Self::with_setting(command, std::env::var("TBRAIN_USAGE_LOG").ok().as_deref())
    }

    fn with_setting(command: &'static str, setting: Option<&str>) -> Self {
        Self {
            ts: String::new(),
            command,
            project: None,
            role: "commander",
            caller: None,
            n_hits: None,
            total_matching: None,
            out_chars: 0,
            duration_ms: 0,
            error_kind: None,
            event: None,
            injected_chars: None,
            push_recall: None,
            started: Instant::now(),
            enabled: setting != Some("0"),
        }
    }

    pub fn enabled(&self) -> bool {
        self.enabled
    }

    pub fn set_counts(&mut self, hits: usize, total: usize) {
        self.n_hits = Some(hits);
        self.total_matching = Some(total);
    }

    pub fn finish(
        mut self,
        role: &AgentRole,
        caller: Option<String>,
        error: Option<&anyhow::Error>,
    ) {
        if self.error_kind.is_none() {
            self.error_kind = error.map(classify_error);
        }
        self.append(&usage_dir(), role, caller);
    }

    fn append(mut self, dir: &Path, role: &AgentRole, caller: Option<String>) {
        if !self.enabled {
            return;
        }
        let now = Local::now();
        self.ts = now.to_rfc3339();
        self.role = if role.is_worker() {
            "worker"
        } else {
            "commander"
        };
        self.caller = caller;
        self.duration_ms = self.started.elapsed().as_millis();
        let _ = (|| -> anyhow::Result<()> {
            let mut line = serde_json::to_vec(&self)?;
            line.push(b'\n');
            fs::create_dir_all(dir)?;
            OpenOptions::new()
                .create(true)
                .append(true)
                .open(dir.join(format!("usage-{}.jsonl", now.format("%Y-%m"))))?
                .write_all(&line)?;
            Ok(())
        })();
    }
}

#[derive(Deserialize)]
struct Sample {
    ts: DateTime<Local>,
    command: String,
    caller: Option<String>,
    event: Option<String>,
    push_recall: Option<bool>,
    duration_ms: u64,
    error_kind: Option<String>,
}

#[derive(Default, Serialize)]
pub struct UsageSummary {
    days: u32,
    total: usize,
    command_callers: BTreeMap<String, BTreeMap<String, usize>>,
    hook_events: BTreeMap<String, usize>,
    push_count: usize,
    push_rate: f64,
    pull_count: usize,
    agent_pull_count: usize,
    p50_ms: Option<u64>,
    p95_ms: Option<u64>,
    errors: BTreeMap<String, usize>,
}

pub fn summarize(days: u32) -> io::Result<UsageSummary> {
    summarize_at(&usage_dir(), days, Local::now())
}

fn summarize_at(dir: &Path, days: u32, now: DateTime<Local>) -> io::Result<UsageSummary> {
    let mut summary = UsageSummary {
        days,
        ..Default::default()
    };
    let files = match fs::read_dir(dir) {
        Ok(files) => files,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(summary),
        Err(e) => return Err(e),
    };
    let mut durations = Vec::new();
    for file in files {
        let file = file?;
        let name = file.file_name();
        let Some(month) = name
            .to_str()
            .and_then(|s| s.strip_prefix("usage-"))
            .and_then(|s| s.strip_suffix(".jsonl"))
        else {
            continue;
        };
        if chrono::NaiveDate::parse_from_str(&format!("{month}-01"), "%Y-%m-%d").is_err() {
            continue;
        }
        let reader = BufReader::new(fs::File::open(file.path())?);
        for line in reader.split(b'\n') {
            // A concurrent append may leave the last line incomplete.
            let Ok(row) = serde_json::from_slice::<Sample>(&line?) else {
                continue;
            };
            if row.ts > now || now - row.ts >= Duration::days(i64::from(days)) {
                continue;
            }
            let caller = row.caller.unwrap_or_else(|| "unknown".into());
            match row.command.as_str() {
                "hook" => {
                    if let Some(event) = row.event {
                        if event == "user_prompt" && row.push_recall == Some(true) {
                            summary.push_count += 1;
                        }
                        *summary.hook_events.entry(event).or_default() += 1;
                    }
                }
                "search" | "read" | "list" => {
                    summary.pull_count += 1;
                    // With no current host, a single recognized parent is an agent.
                    if classify_ancestors("", std::slice::from_ref(&caller)).is_some() {
                        summary.agent_pull_count += 1;
                    }
                }
                _ => {}
            }
            let callers = summary.command_callers.entry(row.command).or_default();
            *callers.entry(caller).or_default() += 1;
            if let Some(kind) = row.error_kind {
                *summary.errors.entry(kind).or_default() += 1;
            }
            durations.push(row.duration_ms);
        }
    }
    if let Some(prompts) = summary.hook_events.get("user_prompt") {
        summary.push_rate = summary.push_count as f64 / *prompts as f64;
    }
    summary.total = durations.len();
    if !durations.is_empty() {
        durations.sort_unstable();
        let percentile = |p: usize| durations[(durations.len() * p).div_ceil(100) - 1];
        summary.p50_ms = Some(percentile(50));
        summary.p95_ms = Some(percentile(95));
    }
    Ok(summary)
}

impl fmt::Display for UsageSummary {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(f, "最近 {} 天，共 {} 次调用", self.days, self.total)?;
        writeln!(f, "命令\t父进程\t次数")?;
        for (command, callers) in &self.command_callers {
            for (caller, count) in callers {
                writeln!(f, "{command}\t{caller}\t{count}")?;
            }
        }
        for (event, count) in &self.hook_events {
            writeln!(f, "Hook {event}  {count}")?;
        }
        let prompts = self.hook_events.get("user_prompt").copied().unwrap_or(0);
        writeln!(
            f,
            "推送触发率 {:.1}%（{}/{prompts}）",
            self.push_rate * 100.,
            self.push_count
        )?;
        writeln!(
            f,
            "Agent 直接拉取 {} 次，全部拉取 {} 次",
            self.agent_pull_count, self.pull_count
        )?;
        if let (Some(p50), Some(p95)) = (self.p50_ms, self.p95_ms) {
            writeln!(f, "耗时 p50 {p50} ms，p95 {p95} ms")?;
        }
        for (kind, count) in &self.errors {
            writeln!(f, "错误 {kind}  {count}")?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_a_missing_role_block_as_not_found() {
        assert_eq!(message_kind("指定角色中找不到块: U6"), "not_found");
    }

    #[test]
    fn usage_is_optional_and_appends_json_lines() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let dir = root.join("usage");
        Usage::with_setting("search", Some("0")).append(&dir, &AgentRole::Commander, None);
        assert!(!dir.exists());
        assert!(!root.join("_usage").exists());

        let mut entry = Usage::with_setting("search", None);
        entry.project = Some("demo".into());
        entry.set_counts(2, 3);
        entry.out_chars = 42;
        entry.append(&dir, &AgentRole::Commander, None);
        let mut hook = Usage::with_setting("hook", None);
        hook.event = Some("user_prompt".into());
        hook.push_recall = Some(true);
        hook.injected_chars = Some(17);
        hook.append(
            &dir,
            &AgentRole::Worker {
                reason: "test".into(),
            },
            Some("pwsh.exe".into()),
        );

        let path = fs::read_dir(dir).unwrap().next().unwrap().unwrap().path();
        let lines = fs::read_to_string(&path).unwrap();
        let rows: Vec<serde_json::Value> = lines
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(rows.len(), 2);
        let search = &rows[0];
        let ts = chrono::DateTime::parse_from_rfc3339(search["ts"].as_str().unwrap()).unwrap();
        assert_eq!(
            path.file_name().unwrap(),
            format!("usage-{}.jsonl", ts.format("%Y-%m")).as_str()
        );
        assert_eq!(search["command"], "search");
        assert_eq!(search["role"], "commander");
        assert_eq!(search["project"], "demo");
        assert!(search.get("query").is_none());
        assert_eq!(search["n_hits"], 2);
        assert_eq!(search["total_matching"], 3);
        assert_eq!(search["out_chars"], 42);
        assert!(search["duration_ms"].is_u64());
        assert!(search.get("caller").unwrap().is_null());
        assert!(search.get("error").is_none());
        assert!(search.get("error_kind").unwrap().is_null());
        assert_eq!(rows[1]["event"], "user_prompt");
        assert_eq!(rows[1]["role"], "worker");
        assert_eq!(rows[1]["caller"], "pwsh.exe");
        assert_eq!(rows[1]["push_recall"], true);
        assert_eq!(rows[1]["injected_chars"], 17);
    }

    #[test]
    fn summary_filters_by_timestamp_and_counts_only_user_prompt_pushes() {
        let tmp = tempfile::tempdir().unwrap();
        let now = DateTime::parse_from_rfc3339("2026-03-01T00:15:00+08:00")
            .unwrap()
            .with_timezone(&Local);
        let mut data = String::from("incomplete\n");
        for i in 1..=21 {
            let (command, caller, event, push) = match i {
                1 => ("hook", "codex.exe", "user_prompt", true),
                2 => ("hook", "codex.exe", "user_prompt", false),
                3 => ("hook", "codex.exe", "pre_invocation", true),
                4 => ("read", "claude", "", false),
                5 => ("list", "pi.exe", "", false),
                6 => ("search", "pwsh.exe", "", false),
                _ => ("search", "codex.exe", "", false),
            };
            let row = serde_json::json!({
                "ts": now - Duration::hours(if i == 21 { 25 } else { 1 }),
                "command": command, "caller": caller, "event": event,
                "push_recall": push, "duration_ms": i,
                "error_kind": match i { 1 | 2 => Some("io"), 5 => Some("not_found"), _ => None },
            });
            data.push_str(&format!("{row}\n"));
        }
        fs::write(tmp.path().join("usage-2026-02.jsonl"), data).unwrap();
        let summary = summarize_at(tmp.path(), 1, now).unwrap();
        assert_eq!(summary.total, 20);
        assert_eq!(summary.command_callers["search"]["codex.exe"], 14);
        assert_eq!(summary.command_callers["search"]["pwsh.exe"], 1);
        assert_eq!(summary.hook_events["user_prompt"], 2);
        assert_eq!(summary.hook_events["pre_invocation"], 1);
        assert_eq!(summary.push_count, 1);
        assert_eq!(summary.push_rate, 0.5);
        assert_eq!(summary.pull_count, 17);
        assert_eq!(summary.agent_pull_count, 16);
        assert_eq!((summary.p50_ms, summary.p95_ms), (Some(10), Some(19)));
        assert_eq!(summary.errors["io"], 2);
        assert_eq!(summary.errors["not_found"], 1);
        assert_eq!(summarize_at(tmp.path(), 2, now).unwrap().total, 21);
    }
}
