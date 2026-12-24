use crate::config::RolePolicy;
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "role", rename_all = "lowercase")]
pub enum AgentRole {
    Commander,
    Worker { reason: String },
}

impl AgentRole {
    pub fn is_worker(&self) -> bool {
        matches!(self, AgentRole::Worker { .. })
    }
}

/// 3-layer deterministic Commander vs Worker classification:
/// 1. Explicit environment variable override (`TBRAIN_IGNORE`, `TBRAIN_ROLE`).
/// 2. Non-interactive / ephemeral payload signals (e.g. `codex exec`, `claude -p`).
/// 3. Ancestor process chain inspection on Windows: if another agent host (or an outer
///    instance of the same host via shell) spawned this process, treat it as a Worker.
pub fn detect_role(host: &str, payload: &Value, policy: &RolePolicy) -> AgentRole {
    detect_role_with(host, payload, policy, collect_ancestor_process_names)
}

pub fn role_and_caller(host: Option<&str>, payload: &Value, policy: &RolePolicy) -> (AgentRole, Option<String>) {
    let ancestors = collect_ancestor_process_names();
    let caller = ancestors.first().cloned();
    let host = host.or_else(|| ancestors.iter().find_map(|name| known_agent_tag(name)));
    let role = detect_role_with(host.unwrap_or(""), payload, policy, || ancestors);
    (role, caller)
}

pub(crate) fn is_antigravity(host: &str) -> bool {
    host.eq_ignore_ascii_case("antigravity") || host.eq_ignore_ascii_case("agy")
}

fn detect_role_with(
    host: &str,
    payload: &Value,
    policy: &RolePolicy,
    ancestors: impl FnOnce() -> Vec<String>,
) -> AgentRole {
    // Layer 1: explicit env override
    if let Ok(v) = std::env::var("TBRAIN_IGNORE") {
        let t = v.trim().to_ascii_lowercase();
        if matches!(t.as_str(), "1" | "true" | "yes") {
            return AgentRole::Worker {
                reason: "env:TBRAIN_IGNORE".to_string(),
            };
        }
    }
    if let Ok(v) = std::env::var("TBRAIN_ROLE") {
        match v.trim().to_ascii_lowercase().as_str() {
            "worker" | "subagent" => {
                return AgentRole::Worker {
                    reason: "env:TBRAIN_ROLE=worker".to_string(),
                };
            }
            "commander" | "main" => return AgentRole::Commander,
            _ => {}
        }
    }

    // Layer 2: non-interactive / subagent payload markers
    if is_antigravity(host) {
        let root = payload["rootConversationId"].as_str().unwrap_or_default().trim();
        if !root.is_empty() && root != payload["conversationId"].as_str().unwrap_or_default().trim() {
            return AgentRole::Worker { reason: "payload:rootConversationId".into() };
        }
        // A short-lived shell may already have broken the CLI's parent chain.
        let cli = ["transcriptPath", "artifactDirectoryPath"].iter()
            .filter_map(|key| payload[key].as_str())
            .any(|path| path.split(['/', '\\']).any(|part| part.eq_ignore_ascii_case("antigravity-cli")));
        if cli && std::env::var_os("CLAUDECODE").is_some() {
            return AgentRole::Worker { reason: "env:CLAUDECODE".into() };
        }
    }
    if payload
        .get("ephemeral")
        .and_then(|v| v.as_bool())
        .unwrap_or(false)
    {
        return AgentRole::Worker {
            reason: "payload:ephemeral".to_string(),
        };
    }
    if payload
        .get("isSubagent")
        .or_else(|| payload.get("is_subagent"))
        .and_then(|v| v.as_bool())
        .unwrap_or(false)
    {
        return AgentRole::Worker {
            reason: "payload:subagent".to_string(),
        };
    }
    if let Some(mode) = payload
        .get("mode")
        .or_else(|| payload.get("thread_source"))
        .and_then(|v| v.as_str())
    {
        let m = mode.to_ascii_lowercase();
        if m.contains("exec") || m.contains("subagent") || m.contains("headless") || m.contains("print")
        {
            return AgentRole::Worker {
                reason: format!("payload:mode={mode}"),
            };
        }
    }

    // Layer 3: ancestor process chain check
    if policy.ignore_subprocesses {
        let ancestors = ancestors();
        if let Some(reason) = classify_ancestors(host, &ancestors) {
            return AgentRole::Worker { reason };
        }
    }

    AgentRole::Commander
}

fn known_agent_tag(proc_name: &str) -> Option<&'static str> {
    let lower = proc_name.to_ascii_lowercase();
    if lower.contains("antigravity") {
        Some("antigravity")
    } else if lower == "codex.exe" || lower == "codex" {
        Some("codex")
    } else if lower == "claude.exe" || lower == "claude" {
        Some("claude")
    } else if lower == "pi.exe" || lower == "pi" || lower.contains("pi-desktop") {
        Some("pi")
    } else if lower.contains("deepseek") || lower == "dsh.exe" {
        Some("dsh")
    } else {
        None
    }
}

pub fn classify_ancestors(current_host: &str, ancestors: &[String]) -> Option<String> {
    let lower_host = current_host.to_ascii_lowercase();
    let normalized_host = match lower_host.as_str() {
        "agy" | "antigravity" => "antigravity",
        "claude-code" | "claude" => "claude",
        "codex" => "codex",
        "pi" => "pi",
        "dsh" => "dsh",
        other => other,
    };

    let mut seen_self = false;
    let mut saw_shell_between = false;
    for name in ancestors {
        let lower = name.to_ascii_lowercase();
        if matches!(
            lower.as_str(),
            "pwsh.exe" | "powershell.exe" | "cmd.exe" | "bash.exe" | "sh.exe"
        ) {
            if seen_self {
                saw_shell_between = true;
            }
            continue;
        }
        if let Some(tag) = known_agent_tag(&lower) {
            if tag != normalized_host {
                return Some(format!("parent_agent:{tag}"));
            }
            if seen_self && saw_shell_between {
                return Some(format!("nested_agent:{tag}"));
            }
            seen_self = true;
        }
    }
    None
}

#[cfg(windows)]
fn collect_ancestor_process_names() -> Vec<String> {
    use std::collections::HashMap;
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W,
        TH32CS_SNAPPROCESS,
    };

    let mut parent_map: HashMap<u32, (u32, String)> = HashMap::new();
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snap == INVALID_HANDLE_VALUE {
            return Vec::new();
        }
        let mut entry: PROCESSENTRY32W = std::mem::zeroed();
        entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
        if Process32FirstW(snap, &mut entry) != 0 {
            loop {
                let len = entry
                    .szExeFile
                    .iter()
                    .position(|&c| c == 0)
                    .unwrap_or(entry.szExeFile.len());
                let name = String::from_utf16_lossy(&entry.szExeFile[..len]);
                parent_map.insert(entry.th32ProcessID, (entry.th32ParentProcessID, name));
                if Process32NextW(snap, &mut entry) == 0 {
                    break;
                }
            }
        }
        CloseHandle(snap);
    }

    let mut out = Vec::new();
    let mut cur = std::process::id();
    for _ in 0..20 {
        let Some((ppid, _)) = parent_map.get(&cur) else {
            break;
        };
        if *ppid == 0 || *ppid == cur {
            break;
        }
        if let Some((_, pname)) = parent_map.get(ppid) {
            out.push(pname.clone());
        }
        cur = *ppid;
    }
    out
}

#[cfg(not(windows))]
fn collect_ancestor_process_names() -> Vec<String> {
    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_worker_spawned_by_antigravity() {
        let ancestors = vec![
            "pwsh.exe".to_string(),
            "codex.exe".to_string(),
            "pwsh.exe".to_string(),
            "Antigravity.exe".to_string(),
        ];
        assert_eq!(
            classify_ancestors("codex", &ancestors),
            Some("parent_agent:antigravity".to_string())
        );
    }

    #[test]
    fn normal_interactive_codex_is_commander() {
        let ancestors = vec![
            "cmd.exe".to_string(),
            "codex.exe".to_string(),
            "WindowsTerminal.exe".to_string(),
            "explorer.exe".to_string(),
        ];
        assert_eq!(classify_ancestors("codex", &ancestors), None);
    }

    #[test]
    fn nested_codex_via_shell_is_worker() {
        let ancestors = vec![
            "codex.exe".to_string(),
            "pwsh.exe".to_string(),
            "codex.exe".to_string(),
        ];
        assert_eq!(
            classify_ancestors("codex", &ancestors),
            Some("nested_agent:codex".to_string())
        );
    }
}
