use crate::role::AgentRole;
use chrono::Local;
use serde::Serialize;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::Path;
use std::time::Instant;

#[derive(Serialize)]
pub struct Usage {
    ts: String,
    command: &'static str,
    pub project: Option<String>,
    role: &'static str,
    caller: Option<String>,
    query: Option<String>,
    pub n_hits: Option<usize>,
    pub total_matching: Option<usize>,
    pub out_chars: usize,
    duration_ms: u128,
    pub error: Option<String>,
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
            query: None,
            n_hits: None,
            total_matching: None,
            out_chars: 0,
            duration_ms: 0,
            error: None,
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

    pub fn set_query(&mut self, query: &str) {
        if self.enabled && !query.is_empty() {
            self.query = Some(query.chars().take(200).collect());
        }
    }

    pub fn set_counts(&mut self, hits: usize, total: usize) {
        self.n_hits = Some(hits);
        self.total_matching = Some(total);
    }

    pub fn finish(mut self, memory_root: &Path, role: &AgentRole, caller: Option<String>) {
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
            let dir = memory_root.join("_usage");
            fs::create_dir_all(&dir)?;
            OpenOptions::new()
                .create(true)
                .append(true)
                .open(dir.join(format!("usage-{}.jsonl", now.format("%Y-%m"))))?
                .write_all(&line)?;
            Ok(())
        })();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn usage_is_optional_and_appends_json_lines() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        Usage::with_setting("search", Some("0")).finish(root, &AgentRole::Commander, None);
        assert!(!root.join("_usage").exists());

        let mut entry = Usage::with_setting("search", None);
        entry.project = Some("demo".into());
        entry.set_query(&"陶".repeat(201));
        entry.set_counts(2, 3);
        entry.out_chars = 42;
        entry.finish(root, &AgentRole::Commander, None);
        let mut hook = Usage::with_setting("hook", None);
        hook.event = Some("user_prompt".into());
        hook.push_recall = Some(true);
        hook.injected_chars = Some(17);
        hook.finish(
            root,
            &AgentRole::Worker {
                reason: "test".into(),
            },
            Some("pwsh.exe".into()),
        );

        let path = fs::read_dir(root.join("_usage"))
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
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
        assert_eq!(search["query"].as_str().unwrap().chars().count(), 200);
        assert_eq!(search["n_hits"], 2);
        assert_eq!(search["total_matching"], 3);
        assert_eq!(search["out_chars"], 42);
        assert!(search["duration_ms"].is_u64());
        assert!(search.get("caller").unwrap().is_null());
        assert!(search.get("error").unwrap().is_null());
        assert_eq!(rows[1]["event"], "user_prompt");
        assert_eq!(rows[1]["role"], "worker");
        assert_eq!(rows[1]["caller"], "pwsh.exe");
        assert_eq!(rows[1]["push_recall"], true);
        assert_eq!(rows[1]["injected_chars"], 17);
    }
}
