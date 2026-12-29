use crate::config::atomic_write;
use anyhow::{anyhow, Result};
use chrono::Local;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::fs;
use std::path::{Path, PathBuf};

pub const ALL_HOSTS: &[&str] = &["antigravity", "codex", "claude", "pi", "dsh"];

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HostStatus {
    pub host: String,
    pub display_name: String,
    pub connected: bool,
    pub status: String, // "connected" | "disconnected" | "needs_trust"
    pub detail: String,
    pub reload_hint: String,
    pub config_paths: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HostActionResult {
    pub host: String,
    pub connected: bool,
    pub detail: String,
    pub reload_hint: String,
    pub modified_files: Vec<String>,
}

fn user_home() -> PathBuf {
    if let Ok(h) = std::env::var("TBRAIN_TEST_USER_HOME") {
        if !h.trim().is_empty() {
            return PathBuf::from(h.trim());
        }
    }
    PathBuf::from(
        std::env::var("USERPROFILE")
            .or_else(|_| std::env::var("HOME"))
            .unwrap_or_else(|_| ".".to_string()),
    )
}

fn backup_if_exists(path: &Path) -> Result<()> {
    if path.exists() {
        let stamp = Local::now().format("%Y%m%d-%H%M%S");
        let bak = PathBuf::from(format!("{}.tbrain-v2-{}.bak", path.display(), stamp));
        let _ = fs::copy(path, bak);
    }
    Ok(())
}

fn read_json_or_empty(path: &Path) -> Result<Value> {
    if !path.exists() {
        return Ok(json!({}));
    }
    let raw = fs::read_to_string(path)?;
    let trimmed = raw.trim_start_matches('\u{feff}').trim();
    if trimmed.is_empty() {
        return Ok(json!({}));
    }
    Ok(serde_json::from_str(trimmed)?)
}

fn is_tbrain_hook_entry(entry: &Value) -> bool {
    match entry.get("hooks").and_then(Value::as_array) {
        Some(group) => group.iter().any(is_tbrain_hook_command),
        None => is_tbrain_hook_command(entry),
    }
}

fn is_tbrain_hook_command(entry: &Value) -> bool {
    ["command", "commandWindows"]
        .into_iter()
        .filter_map(|key| entry.get(key).and_then(Value::as_str))
        .any(|command| {
            let command = command.trim_start();
            let command = command.strip_prefix('&').unwrap_or(command).trim_start();
            let invocation = if let Some(quoted) = command.strip_prefix('"') {
                quoted.split_once('"')
            } else if let Some(quoted) = command.strip_prefix('\'') {
                quoted.split_once('\'')
            } else {
                command.split_once(char::is_whitespace)
            };
            invocation.is_some_and(|(path, args)| {
                let name = path.rsplit(['/', '\\']).next().unwrap_or(path);
                name.to_ascii_lowercase().contains("tbrain")
                    && args.split_whitespace().next().is_some_and(|arg| arg.eq_ignore_ascii_case("hook"))
            })
        })
}

pub fn normalize_host_name(raw: &str) -> Result<&'static str> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "agy" | "antigravity" => Ok("antigravity"),
        "codex" => Ok("codex"),
        "claude" | "claude-code" => Ok("claude"),
        "pi" => Ok("pi"),
        "dsh" => Ok("dsh"),
        other => Err(anyhow!("不支持的宿主: {}", other)),
    }
}

pub fn status_all(exe_path: &Path) -> Vec<HostStatus> {
    ALL_HOSTS
        .iter()
        .map(|h| mark_stale_exe(status_host(h, exe_path), exe_path))
        .collect()
}

/// A connected host whose hook config no longer references `exe_path`
/// (e.g. Tbrain was reinstalled or moved) is reported as `stale`.
fn mark_stale_exe(mut st: HostStatus, exe_path: &Path) -> HostStatus {
    if !st.connected || !exe_path.is_file() {
        return st;
    }
    let raw = exe_path.display().to_string();
    let needles: Vec<String> = [
        raw.clone(),
        raw.replace('\\', "\\\\"),
        raw.replace('\\', "/"),
    ]
    .into_iter()
    .map(|s| s.to_lowercase())
    .collect();
    let references_current = st.config_paths.iter().any(|p| {
        fs::read_to_string(p)
            .map(|text| {
                let text = text.to_lowercase();
                needles.iter().any(|n| text.contains(n.as_str()))
            })
            .unwrap_or(false)
    });
    if !references_current {
        st.status = "stale".into();
        st.detail = format!("钩子仍指向旧位置的 tbrain.exe，需要重新接通到 {}", raw);
    } else if st.host == "pi" && st.config_paths.iter().any(|p| fs::read_to_string(p).is_ok_and(|text| text != pi_extension_source(&raw))) {
        // An upgrade replaces tbrain.exe but not the extension, which decides what Pi records.
        st.status = "stale".into();
        st.detail = "Pi 扩展是旧版本写的（或被改过），新功能不会生效，需要重新接通".into();
    }
    st
}

pub fn status_host(host: &str, _exe_path: &Path) -> HostStatus {
    let home = user_home();
    match host {
        "antigravity" => {
            let p = home.join(".gemini").join("config").join("hooks.json");
            let doc = read_json_or_empty(&p).unwrap_or_else(|_| json!({}));
            let connected = agy_has_tbrain(&doc);
            let schema_errors = agy_schema_errors(&doc);
            let (status, detail) = if !connected {
                ("disconnected", "未接入，清爽隔离状态".to_string())
            } else if !schema_errors.is_empty() {
                // Antigravity rejects the WHOLE file when any handler is malformed,
                // so a legacy Claude-style wrapper means no hook runs at all.
                (
                    "stale",
                    format!(
                        "hooks.json 格式不被 Antigravity 接受（整个文件不会加载），需要重新接通：{}",
                        schema_errors.join("；")
                    ),
                )
            } else {
                ("connected", "已接入全局 Hook（SessionStart / PreInvocation / Stop）".to_string())
            };
            HostStatus {
                host: "antigravity".into(),
                display_name: "Antigravity".into(),
                connected,
                status: status.into(),
                detail,
                reload_hint: "下一轮新会话自动生效".into(),
                config_paths: vec![p.display().to_string()],
            }
        }
        "codex" => {
            let p = home.join(".codex").join("hooks.json");
            let connected = has_tbrain_in_json(&p);
            HostStatus {
                host: "codex".into(),
                display_name: "Codex".into(),
                connected,
                status: if connected { "connected" } else { "disconnected" }.into(),
                detail: if connected {
                    "已写入 Codex hooks.json（仅 Tbrain 块，保留其他钩子）".into()
                } else {
                    "未接入，清爽隔离状态".into()
                },
                reload_hint: "重开 Codex，首次接入需在 Codex 中运行 /hooks 信任".into(),
                config_paths: vec![p.display().to_string()],
            }
        }
        "claude" => {
            let p = home.join(".claude").join("settings.json");
            let connected = has_tbrain_in_json(&p);
            HostStatus {
                host: "claude".into(),
                display_name: "Claude Code".into(),
                connected,
                status: if connected { "connected" } else { "disconnected" }.into(),
                detail: if connected {
                    "已写入 Claude Code settings.json（保留原有钩子）".into()
                } else {
                    "未接入，清爽隔离状态".into()
                },
                reload_hint: "新开 Claude Code 会话生效".into(),
                config_paths: vec![p.display().to_string()],
            }
        }
        "pi" => {
            let p = home.join(".pi").join("agent").join("extensions").join("tbrain-v2.ts");
            let connected = p.exists();
            HostStatus {
                host: "pi".into(),
                display_name: "Pi".into(),
                connected,
                status: if connected { "connected" } else { "disconnected" }.into(),
                detail: if connected {
                    "已安装独立扩展 tbrain-v2.ts".into()
                } else {
                    "未接入，清爽隔离状态".into()
                },
                reload_hint: "新开 Pi 会话或执行 /reload 生效".into(),
                config_paths: vec![p.display().to_string()],
            }
        }
        "dsh" => {
            let patch = home
                .join(".dsh")
                .join("profiles")
                .join("desktop")
                .join("cordis.patch.yml");
            let plugin = crate::config::app_home()
                .join("integrations")
                .join("tbrain-v2-dsh.mjs");
            let connected = patch.exists()
                && fs::read_to_string(&patch)
                    .map(|s| s.contains("tbrain-v2-hook"))
                    .unwrap_or(false)
                && plugin.exists();
            HostStatus {
                host: "dsh".into(),
                display_name: "DSH (DeepSeek Harness)".into(),
                connected,
                status: if connected { "connected" } else { "disconnected" }.into(),
                detail: if connected {
                    "已接入 DSH 原生 Hook 插件".into()
                } else {
                    "未接入，清爽隔离状态".into()
                },
                reload_hint: "完整退出并重开 DSH 后生效".into(),
                config_paths: vec![patch.display().to_string(), plugin.display().to_string()],
            }
        }
        _ => HostStatus {
            host: host.into(),
            display_name: host.into(),
            connected: false,
            status: "disconnected".into(),
            detail: "未知宿主".into(),
            reload_hint: String::new(),
            config_paths: Vec::new(),
        },
    }
}

fn has_tbrain_in_json(path: &Path) -> bool {
    let Ok(val) = read_json_or_empty(path) else {
        return false;
    };
    let Some(hooks) = val.get("hooks").and_then(|v| v.as_object()) else {
        return false;
    };
    for (_ev, arr) in hooks {
        if let Some(list) = arr.as_array() {
            if list.iter().any(is_tbrain_hook_entry) {
                return true;
            }
        }
    }
    false
}

/// Claude Code rejects `hookSpecificOutput` on PostCompact (input-only event); SessionStart
/// already fires again with `source: "compact"`, so re-injection after compaction goes there.
const CLAUDE_HOOK_EVENTS: [(&str, &str); 3] = [
    ("SessionStart", "session_start"),
    ("UserPromptSubmit", "user_prompt"),
    ("Stop", "stop"),
];

/// The extension Pi loads; tbrain-cli tests run it under Node.
pub fn pi_extension_source(exe_str: &str) -> String {
    let escaped = exe_str.replace('\\', "\\\\").replace('"', "\\\"");
    format!(
        r#"// Tbrain V2 minimal Pi extension (auto-generated; safe to remove cleanly)
import {{ spawnSync }} from "node:child_process";

const TBRAIN_EXE = "{escaped}";

function callHook(event: string, payload: Record<string, unknown>): string {{
  try {{
    const res = spawnSync(TBRAIN_EXE, ["hook", "--host", "pi", "--event", event], {{
      input: JSON.stringify(payload),
      encoding: "utf8",
      timeout: 8000,
    }});
    if (!res.stdout) return "";
    const parsed = JSON.parse(res.stdout.trim());
    return typeof parsed?.additionalContext === "string" ? parsed.additionalContext : "";
  }} catch {{
    return "";
  }}
}}

// Pi has no prompt-submit hook and no ctx.injectSystemMessage: context is injected by returning
// a message from before_agent_start, and replies are read from agent_end's messages.
const startupNotes = new Map<string, string>();
// The prompt that started the current run, already recorded when it started.
const startedWith = new Map<string, string>();
const sessionId = (ctx: any): string => ctx?.sessionManager?.getSessionId?.() ?? "";
const cwdOf = (ctx: any): string => ctx?.cwd ?? process.cwd();
// Pi Desktop marks the sessions it opens for subagents; their prompts are written by an agent.
const isSubagent = (ctx: any): boolean =>
  (ctx?.sessionManager?.getEntries?.() ?? []).some(
    (e: any) => e?.type === "custom" && e?.customType === "pi-web:subagent",
  );
const base = (ctx: any) => ({{ cwd: cwdOf(ctx), session_id: sessionId(ctx) }});

function textOf(content: any): string {{
  if (typeof content === "string") return content;
  return (content ?? [])
    .filter((c: any) => c?.type === "text" && typeof c.text === "string")
    .map((c: any) => c.text)
    .join("\n");
}}

function assistantText(messages: any[]): string {{
  return textOf([...(messages ?? [])].reverse().find((m: any) => m?.role === "assistant")?.content);
}}

export default function (pi: any) {{
  const compacted = new Map<string, {{ id: string; note: string }}>();
  pi.on("session_start", async (_ev: any, ctx: any) => {{
    const sid = sessionId(ctx);
    const note = callHook("session_start", {{ ...base(ctx), is_subagent: isSubagent(ctx) }});
    if (note) startupNotes.set(sid, note);
  }});
  pi.on("session_compact", async (ev: any, ctx: any) => {{
    const sid = sessionId(ctx);
    const id = ev.compactionEntry?.id;
    if (id && compacted.get(sid)?.id === id) return;
    const note = callHook("post_compact", {{ ...base(ctx), is_subagent: isSubagent(ctx) }});
    if (!note) return;
    startupNotes.delete(sid);
    compacted.set(sid, {{ id, note }});
    pi.sendMessage({{ customType: "tbrain", content: note, display: false }}, {{ triggerTurn: false }});
  }});
  // While running, Pi flushes triggerTurn:false at turn_end, after the next request or retry.
  pi.on("context", (ev: any, ctx: any) => {{
    const pending = compacted.get(sessionId(ctx));
    if (!pending?.note) return;
    const content = pending.note;
    // A failed request is retried before the message is flushed, so repeat it until it is there.
    if (ev.messages.some((m: any) => m.customType === "tbrain" && m.content === content)) {{
      pending.note = "";
      return;
    }}
    const message = {{ role: "custom", customType: "tbrain", content, display: false, timestamp: Date.now() }};
    return {{ messages: [...ev.messages, message] }};
  }});
  pi.on("before_agent_start", async (ev: any, ctx: any) => {{
    if (ev?.messageType !== "user") return;
    const sid = sessionId(ctx);
    const parts: string[] = [];
    const startup = startupNotes.get(sid);
    if (startup) {{
      parts.push(startup);
      startupNotes.delete(sid);
    }}
    if (!isSubagent(ctx)) {{
      const prompt = ev?.prompt ?? "";
      startedWith.set(sid, prompt.trim());
      const recall = callHook("user_prompt", {{ ...base(ctx), prompt }});
      if (recall) parts.push(recall);
    }}
    if (parts.length === 0) return;
    return {{ message: {{ customType: "tbrain", content: parts.join("\n\n"), display: false }} }};
  }});
  // Messages sent while the agent works never reach before_agent_start; this event covers all.
  pi.on("message_end", async (ev: any, ctx: any) => {{
    if (ev?.message?.role !== "user" || isSubagent(ctx)) return;
    const prompt = textOf(ev.message.content);
    const sid = sessionId(ctx);
    const known = startedWith.get(sid);
    startedWith.delete(sid);
    if (!prompt.trim() || prompt.trim() === known) return;
    callHook("user_message", {{ ...base(ctx), prompt }});
  }});
  pi.on("agent_end", async (ev: any, ctx: any) => {{
    const reply = assistantText(ev?.messages);
    if (!reply || isSubagent(ctx)) return;
    callHook("stop", {{ ...base(ctx), assistant_reply: reply }});
  }});
}}
"#
    )
}

pub fn connect_host(host: &str, exe_path: &Path) -> Result<HostActionResult> {
    let h = normalize_host_name(host)?;
    let exe_str = exe_path.display().to_string();
    let home = user_home();

    match h {
        "antigravity" => {
            let path = home.join(".gemini").join("config").join("hooks.json");
            backup_if_exists(&path)?;
            let mut root = read_json_or_empty(&path)?;
            apply_agy_tbrain_hooks(&mut root, &exe_str);
            atomic_write(&path, serde_json::to_string_pretty(&root)?.as_bytes())?;
            Ok(HostActionResult {
                host: h.into(),
                connected: true,
                detail: "已接通 Antigravity Hook".into(),
                reload_hint: "下一轮新会话自动生效".into(),
                modified_files: vec![path.display().to_string()],
            })
        }
        "codex" => {
            let path = home.join(".codex").join("hooks.json");
            backup_if_exists(&path)?;
            let mut root = read_json_or_empty(&path)?;
            apply_codex_tbrain_hooks(&mut root, &exe_str);
            atomic_write(&path, serde_json::to_string_pretty(&root)?.as_bytes())?;
            Ok(HostActionResult {
                host: h.into(),
                connected: true,
                detail: "已接通 Codex Hook（保留原有 Orca 等其他钩子）".into(),
                reload_hint: "请重开 Codex 并运行 /hooks 信任 Tbrain 钩子".into(),
                modified_files: vec![path.display().to_string()],
            })
        }
        "claude" => {
            let path = home.join(".claude").join("settings.json");
            backup_if_exists(&path)?;
            let mut root = read_json_or_empty(&path)?;
            strip_tbrain_hooks_from_json(&mut root);
            let hooks = ensure_hooks_obj(&mut root);
            for (ev_name, ev_arg) in CLAUDE_HOOK_EVENTS {
                let cmd = format!("\"{}\" hook --host claude --event {}", exe_str, ev_arg);
                push_hook_group(hooks, ev_name, json!({
                    "hooks": [{ "type": "command", "command": cmd, "timeout": 8 }]
                }));
            }
            atomic_write(&path, serde_json::to_string_pretty(&root)?.as_bytes())?;
            Ok(HostActionResult {
                host: h.into(),
                connected: true,
                detail: "已接通 Claude Code Hook".into(),
                reload_hint: "新开 Claude Code 会话生效".into(),
                modified_files: vec![path.display().to_string()],
            })
        }
        "pi" => {
            let ext_dir = home.join(".pi").join("agent").join("extensions");
            fs::create_dir_all(&ext_dir)?;
            let path = ext_dir.join("tbrain-v2.ts");
            let code = pi_extension_source(&exe_str);
            atomic_write(&path, code.as_bytes())?;
            Ok(HostActionResult {
                host: h.into(),
                connected: true,
                detail: "已安装 Pi 独立扩展 tbrain-v2.ts".into(),
                reload_hint: "新开 Pi 会话或运行 /reload 生效".into(),
                modified_files: vec![path.display().to_string()],
            })
        }
        "dsh" => {
            let int_dir = crate::config::app_home().join("integrations");
            fs::create_dir_all(&int_dir)?;
            let plugin_path = int_dir.join("tbrain-v2-dsh.mjs");
            let escaped = exe_str.replace('\\', "\\\\").replace('"', "\\\"");
            let plugin_code = format!(
                r#"// Tbrain V2 minimal DSH hook plugin
import {{ spawnSync }} from "node:child_process";
const TBRAIN_EXE = "{escaped}";
export const name = "tbrain-v2-hook";
export function apply(ctx) {{
  const run = (event, payload) => {{
    try {{
      const r = spawnSync(TBRAIN_EXE, ["hook", "--host", "dsh", "--event", event], {{
        input: JSON.stringify(payload), encoding: "utf8", timeout: 8000,
      }});
      return r.stdout ? JSON.parse(r.stdout.trim()) : {{}};
    }} catch {{ return {{}}; }}
  }};
  if (ctx?.on) {{
    ctx.on("session/start", (ev) => run("session_start", ev || {{}}));
    ctx.on("user/prompt", (ev) => run("user_prompt", ev || {{}}));
    ctx.on("turn/end", (ev) => run("stop", ev || {{}}));
  }}
}}
"#
            );
            atomic_write(&plugin_path, plugin_code.as_bytes())?;

            let patch_path = home
                .join(".dsh")
                .join("profiles")
                .join("desktop")
                .join("cordis.patch.yml");
            backup_if_exists(&patch_path)?;
            let existing = if patch_path.exists() {
                strip_tbrain_block_from_dsh_yaml(&fs::read_to_string(&patch_path)?)
            } else {
                String::new()
            };
            let plugin_uri = format!(
                "file:///{}",
                plugin_path.display().to_string().replace('\\', "/")
            );
            let block = format!(
                "# >>> tbrain-v2-hook >>>\n- insert:\n    - id: tbrain-v2-hook\n      name: \"{}\"\n# <<< tbrain-v2-hook <<<\n",
                plugin_uri
            );
            let combined = if existing.trim().is_empty() {
                block
            } else {
                format!("{}\n{}", existing.trim_end(), block)
            };
            atomic_write(&patch_path, combined.as_bytes())?;
            Ok(HostActionResult {
                host: h.into(),
                connected: true,
                detail: "已接通 DSH 原生 Hook 插件".into(),
                reload_hint: "完整退出并重开 DSH 后生效".into(),
                modified_files: vec![
                    patch_path.display().to_string(),
                    plugin_path.display().to_string(),
                ],
            })
        }
        _ => Err(anyhow!("不支持的宿主: {}", h)),
    }
}

pub fn disconnect_host(host: &str) -> Result<HostActionResult> {
    let h = normalize_host_name(host)?;
    let home = user_home();

    match h {
        "antigravity" => {
            let path = home.join(".gemini").join("config").join("hooks.json");
            let mut modified = Vec::new();
            if path.exists() {
                backup_if_exists(&path)?;
                let mut root = read_json_or_empty(&path)?;
                if strip_agy_tbrain_hooks(&mut root) > 0 {
                    atomic_write(&path, serde_json::to_string_pretty(&root)?.as_bytes())?;
                    modified.push(path.display().to_string());
                }
            }
            Ok(HostActionResult {
                host: h.into(),
                connected: false,
                detail: "已清爽断开 Antigravity（仅移除 Tbrain 块，零残留）".into(),
                reload_hint: "下一轮新会话立即脱离".into(),
                modified_files: modified,
            })
        }
        "codex" => {
            let path = home.join(".codex").join("hooks.json");
            let mut modified = Vec::new();
            if path.exists() {
                backup_if_exists(&path)?;
                let mut root = read_json_or_empty(&path)?;
                if strip_tbrain_hooks_from_json(&mut root) > 0 {
                    atomic_write(&path, serde_json::to_string_pretty(&root)?.as_bytes())?;
                    modified.push(path.display().to_string());
                }
            }
            Ok(HostActionResult {
                host: h.into(),
                connected: false,
                detail: "已清爽断开 Codex（原有 Orca 等钩子完好保留）".into(),
                reload_hint: "重开 Codex 后完全脱离".into(),
                modified_files: modified,
            })
        }
        "claude" => {
            let path = home.join(".claude").join("settings.json");
            let mut modified = Vec::new();
            if path.exists() {
                backup_if_exists(&path)?;
                let mut root = read_json_or_empty(&path)?;
                if strip_tbrain_hooks_from_json(&mut root) > 0 {
                    atomic_write(&path, serde_json::to_string_pretty(&root)?.as_bytes())?;
                    modified.push(path.display().to_string());
                }
            }
            Ok(HostActionResult {
                host: h.into(),
                connected: false,
                detail: "已清爽断开 Claude Code（原有钩子完好保留）".into(),
                reload_hint: "新开 Claude Code 会话生效".into(),
                modified_files: modified,
            })
        }
        "pi" => {
            let path = home.join(".pi").join("agent").join("extensions").join("tbrain-v2.ts");
            let mut modified = Vec::new();
            if path.exists() {
                fs::remove_file(&path)?;
                modified.push(path.display().to_string());
            }
            Ok(HostActionResult {
                host: h.into(),
                connected: false,
                detail: "已移除 Pi 扩展 tbrain-v2.ts，清爽脱离".into(),
                reload_hint: "新开 Pi 会话或 /reload 生效".into(),
                modified_files: modified,
            })
        }
        "dsh" => {
            let patch_path = home
                .join(".dsh")
                .join("profiles")
                .join("desktop")
                .join("cordis.patch.yml");
            let plugin_path = crate::config::app_home()
                .join("integrations")
                .join("tbrain-v2-dsh.mjs");
            let mut modified = Vec::new();
            if patch_path.exists() {
                backup_if_exists(&patch_path)?;
                let raw = fs::read_to_string(&patch_path)?;
                let cleaned = strip_tbrain_block_from_dsh_yaml(&raw);
                if cleaned != raw {
                    atomic_write(&patch_path, cleaned.as_bytes())?;
                    modified.push(patch_path.display().to_string());
                }
            }
            if plugin_path.exists() {
                fs::remove_file(&plugin_path)?;
                modified.push(plugin_path.display().to_string());
            }
            Ok(HostActionResult {
                host: h.into(),
                connected: false,
                detail: "已清爽断开 DSH 原生 Hook 插件".into(),
                reload_hint: "完整退出并重开 DSH 后完全脱离".into(),
                modified_files: modified,
            })
        }
        _ => Err(anyhow!("不支持的宿主: {}", h)),
    }
}

fn ensure_hooks_obj(root: &mut Value) -> &mut serde_json::Map<String, Value> {
    if !root.is_object() {
        *root = json!({});
    }
    let obj = root.as_object_mut().unwrap();
    if !obj.get("hooks").map(|v| v.is_object()).unwrap_or(false) {
        obj.insert("hooks".into(), json!({}));
    }
    obj.get_mut("hooks").unwrap().as_object_mut().unwrap()
}

fn push_hook_group(hooks: &mut serde_json::Map<String, Value>, event_name: &str, group: Value) {
    let arr = hooks
        .entry(event_name.to_string())
        .or_insert_with(|| json!([]));
    if let Some(list) = arr.as_array_mut() {
        list.push(group);
    }
}

fn apply_codex_tbrain_hooks(root: &mut Value, exe_str: &str) {
    strip_tbrain_hooks_from_json(root);
    let hooks = ensure_hooks_obj(root);
    for (event, arg) in [
        ("SessionStart", "session_start"),
        ("UserPromptSubmit", "user_prompt"),
        ("Stop", "stop"),
    ] {
        let command = format!("\"{exe_str}\" hook --host codex --event {arg}");
        let command_windows = format!("& \"{exe_str}\" hook --host codex --event {arg}");
        push_hook_group(hooks, event, json!({
            "hooks": [{
                "type": "command",
                "command": command,
                "commandWindows": command_windows,
                "timeout": 8
            }]
        }));
    }
}

fn strip_tbrain_hooks_from_json(root: &mut Value) -> usize {
    let Some(hooks) = root.get_mut("hooks").and_then(|v| v.as_object_mut()) else {
        return 0;
    };
    let mut removed = 0usize;
    for list in hooks.values_mut().filter_map(Value::as_array_mut) {
        list.retain_mut(|entry| {
            if let Some(group) = entry.get_mut("hooks").and_then(Value::as_array_mut) {
                let before = group.len();
                group.retain(|handler| !is_tbrain_hook_command(handler));
                removed += before - group.len();
                before == 0 || !group.is_empty()
            } else if is_tbrain_hook_command(entry) {
                removed += 1;
                false
            } else {
                true
            }
        });
    }
    removed
}

// ---------------------------------------------------------------------------
// Antigravity hooks.json
//
// Unlike Claude Code / Codex (`{"hooks": {Event: [{matcher?, hooks: [...]}]}}`),
// Antigravity keys the top level by *hook name*, and each name maps events to
// handler lists. SessionStart / PreInvocation / PostInvocation / Stop are FLAT
// (handlers directly); only PreToolUse / PostToolUse use `{matcher, hooks}`
// groups. One malformed handler makes Antigravity reject the whole file
// (language_server.log: "Failed to parse hooks file ... must specify 'command'").
// Source: Antigravity built-in skill `agy-customizations/docs/hooks.md`.
// ---------------------------------------------------------------------------

const AGY_HOOK_NAME: &str = "tbrain";
const AGY_FLAT_EVENTS: [&str; 4] = ["SessionStart", "PreInvocation", "PostInvocation", "Stop"];
const AGY_GROUPED_EVENTS: [&str; 2] = ["PreToolUse", "PostToolUse"];
const AGY_TBRAIN_EVENTS: [(&str, &str); 3] = [
    ("SessionStart", "session_start"),
    ("PreInvocation", "pre_invocation"),
    ("Stop", "stop"),
];

fn is_agy_event(key: &str) -> bool {
    AGY_FLAT_EVENTS.contains(&key) || AGY_GROUPED_EVENTS.contains(&key)
}

/// Replace every Tbrain handler in an Antigravity hooks.json with one named
/// `tbrain` hook in the format Antigravity accepts. Other hooks are kept.
fn apply_agy_tbrain_hooks(root: &mut Value, exe_str: &str) {
    strip_agy_tbrain_hooks(root);
    if !root.is_object() {
        *root = json!({});
    }
    let mut spec = serde_json::Map::new();
    for (ev_name, ev_arg) in AGY_TBRAIN_EVENTS {
        let cmd = format!("\"{}\" hook --host antigravity --event {}", exe_str, ev_arg);
        spec.insert(
            ev_name.into(),
            json!([{ "type": "command", "command": cmd, "timeout": 8 }]),
        );
    }
    root.as_object_mut()
        .unwrap()
        .insert(AGY_HOOK_NAME.into(), Value::Object(spec));
}

/// Remove Tbrain handlers from every named hook (including the legacy
/// Claude-style `"hooks"` wrapper older Tbrain wrote). A named hook left with
/// no events after the removal is dropped; untouched hooks stay as they were.
fn strip_agy_tbrain_hooks(root: &mut Value) -> usize {
    let Some(obj) = root.as_object_mut() else {
        return 0;
    };
    let mut removed = 0usize;
    let names: Vec<String> = obj.keys().cloned().collect();
    for name in names {
        let Some(spec) = obj.get_mut(&name).and_then(|v| v.as_object_mut()) else {
            continue;
        };
        let mut removed_here = 0usize;
        let events: Vec<String> = spec.keys().filter(|k| is_agy_event(k)).cloned().collect();
        for ev in &events {
            if let Some(list) = spec.get_mut(ev).and_then(|v| v.as_array_mut()) {
                let before = list.len();
                list.retain(|entry| !is_tbrain_hook_entry(entry));
                removed_here += before - list.len();
            }
        }
        if removed_here == 0 {
            continue;
        }
        removed += removed_here;
        for ev in &events {
            if spec.get(ev).and_then(|v| v.as_array()).is_some_and(|l| l.is_empty()) {
                spec.remove(ev);
            }
        }
        if !spec.keys().any(|k| is_agy_event(k)) {
            obj.remove(&name);
        }
    }
    removed
}

fn agy_has_tbrain(root: &Value) -> bool {
    root.as_object().is_some_and(|obj| {
        obj.values().filter_map(|v| v.as_object()).any(|spec| {
            spec.iter()
                .filter(|(k, _)| is_agy_event(k))
                .filter_map(|(_, v)| v.as_array())
                .any(|list| list.iter().any(is_tbrain_hook_entry))
        })
    })
}

/// Mirror of Antigravity's parse rules (hooks.go "invalid hook"), used to flag
/// files Antigravity would refuse to load.
fn agy_schema_errors(root: &Value) -> Vec<String> {
    let mut errs = Vec::new();
    let Some(obj) = root.as_object() else {
        return vec!["顶层不是 JSON 对象".into()];
    };
    let handler_ok = |h: &Value| {
        h.get("command").and_then(|c| c.as_str()).is_some_and(|c| !c.trim().is_empty())
    };
    for (name, spec) in obj {
        let Some(spec) = spec.as_object() else {
            errs.push(format!("{name}: 不是对象"));
            continue;
        };
        for (ev, list) in spec.iter().filter(|(k, _)| is_agy_event(k)) {
            let Some(list) = list.as_array() else {
                errs.push(format!("{name}.{ev}: 不是数组"));
                continue;
            };
            for (i, item) in list.iter().enumerate() {
                let ok = if AGY_FLAT_EVENTS.contains(&ev.as_str()) {
                    handler_ok(item)
                } else {
                    item.get("hooks")
                        .and_then(|h| h.as_array())
                        .is_some_and(|hs| hs.iter().all(handler_ok))
                };
                if !ok {
                    errs.push(format!("{name}.{ev}[{i}] 缺少 command 或结构不对"));
                }
            }
        }
    }
    errs
}

fn strip_tbrain_block_from_dsh_yaml(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut start = None;
    for line in raw.split_inclusive('\n') {
        match line.trim() {
            "# >>> tbrain-v2-hook >>>" => start = Some(out.len()),
            "# <<< tbrain-v2-hook <<<" => {
                if let Some(start) = start.take() {
                    out.truncate(start);
                    continue;
                }
            }
            _ => {}
        }
        out.push_str(line);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn claude_hooks_skip_input_only_post_compact() {
        let events: Vec<_> = CLAUDE_HOOK_EVENTS.iter().map(|(name, _)| *name).collect();
        assert_eq!(events, ["SessionStart", "UserPromptSubmit", "Stop"]);
    }

    #[test]
    fn pi_prompt_handler_injects_hook_context() {
        // Pi 1.9 API: no user_prompt_submit event and no ctx.injectSystemMessage.
        let code = pi_extension_source("tbrain.exe");
        assert!(!code.contains("user_prompt_submit"));
        assert!(!code.contains("injectSystemMessage("));
        let (_, prompt_handler) = code.split_once("pi.on(\"before_agent_start\",").unwrap();
        let (prompt_handler, _) = prompt_handler.split_once("\n  });").unwrap();
        assert!(prompt_handler.contains("const recall = callHook(\"user_prompt\","));
        assert!(prompt_handler.contains("return { message: { customType: \"tbrain\""));
        assert!(code.contains("pi.on(\"agent_end\","));
    }

    fn legacy_agy_doc() -> Value {
        // What Tbrain <= 2.6.0 wrote (rejected by Antigravity), next to a valid Orca hook.
        json!({
            "orca-status": {
                "PreInvocation": [{ "type": "command", "command": "C:/Users/x/.orca/agent-hooks/antigravity-pre-invocation.cmd", "timeout": 10 }],
                "PreToolUse": [{ "matcher": "*", "hooks": [{ "type": "command", "command": "C:/orca/pre-tool.cmd" }] }]
            },
            "hooks": {
                "PreInvocation": [{ "hooks": [{ "type": "command", "command": "\"C:\\Tbrain\\tbrain.exe\" hook --host antigravity --event pre_invocation", "timeout": 8 }] }],
                "SessionStart": [{ "hooks": [{ "type": "command", "command": "\"C:\\Tbrain\\tbrain.exe\" hook --host antigravity --event session_start", "timeout": 8 }] }],
                "Stop": [{ "hooks": [{ "type": "command", "command": "\"C:\\Tbrain\\tbrain.exe\" hook --host antigravity --event stop", "timeout": 8 }] }]
            }
        })
    }

    #[test]
    fn agy_schema_check_flags_legacy_wrapper() {
        let errs = agy_schema_errors(&legacy_agy_doc());
        assert_eq!(errs.len(), 3, "{errs:?}");
        assert!(errs.iter().all(|e| e.starts_with("hooks.")));
        assert!(agy_has_tbrain(&legacy_agy_doc()));
    }

    #[test]
    fn agy_connect_writes_flat_named_hook_and_keeps_others() {
        let mut doc = legacy_agy_doc();
        apply_agy_tbrain_hooks(&mut doc, r"C:\New\tbrain.exe");
        assert!(agy_schema_errors(&doc).is_empty(), "{:?}", agy_schema_errors(&doc));
        assert!(doc.get("hooks").is_none(), "legacy wrapper must be removed");
        assert_eq!(doc["orca-status"], legacy_agy_doc()["orca-status"]);
        for (ev, arg) in AGY_TBRAIN_EVENTS {
            let list = doc["tbrain"][ev].as_array().unwrap();
            assert_eq!(list.len(), 1);
            let cmd = list[0]["command"].as_str().unwrap();
            assert!(cmd.contains(r"C:\New\tbrain.exe") && cmd.ends_with(&format!("--event {arg}")));
        }
        // Idempotent: connecting again does not duplicate handlers.
        let once = doc.clone();
        apply_agy_tbrain_hooks(&mut doc, r"C:\New\tbrain.exe");
        assert_eq!(doc, once);
    }

    #[test]
    fn agy_disconnect_removes_only_tbrain() {
        let mut doc = legacy_agy_doc();
        apply_agy_tbrain_hooks(&mut doc, "tbrain.exe");
        assert_eq!(strip_agy_tbrain_hooks(&mut doc), 3);
        assert!(!agy_has_tbrain(&doc));
        assert_eq!(doc, json!({ "orca-status": legacy_agy_doc()["orca-status"] }));
        // A user hook that merely shares an event keeps its other handlers.
        let mut mixed = json!({ "mine": { "Stop": [
            { "command": "notify.cmd" },
            { "command": "tbrain.exe hook --host antigravity --event stop" }
        ] } });
        assert_eq!(strip_agy_tbrain_hooks(&mut mixed), 1);
        assert_eq!(mixed, json!({ "mine": { "Stop": [{ "command": "notify.cmd" }] } }));
    }

    #[test]
    fn strip_tbrain_preserves_other_hooks() {
        let mut doc = json!({
            "hooks": {
                "SessionStart": [
                    { "hooks": [{ "type": "command", "command": "C:/orca/codex-hook.cmd" }] },
                    { "hooks": [{ "type": "command", "command": "\"tbrain.exe\" hook --host codex --event session_start" }] }
                ]
            }
        });
        let removed = strip_tbrain_hooks_from_json(&mut doc);
        assert_eq!(removed, 1);
        let arr = doc["hooks"]["SessionStart"].as_array().unwrap();
        assert_eq!(arr.len(), 1);
        assert!(arr[0].to_string().contains("orca"));
    }

    #[test]
    fn codex_disconnect_and_reconnect_preserve_other_commands_in_a_shared_group() {
        let orca = json!({"type": "command", "command": "C:/Tbrain/tools/orca-hook.cmd", "timeout": 10});
        let group_with_orca = json!({"matcher": "*", "hooks": [orca]});
        let mut doc = json!({
            "hooks": {
                "SessionStart": [
                    {
                        "matcher": "*",
                        "hooks": [
                            {"type": "command", "command": "\"C:/old/tbrain.exe\" hook --host codex --event session_start"},
                            orca
                        ]
                    },
                    {"type": "command", "commandWindows": "& \"C:/old/tbrain.exe\" hook --host codex --event session_start"}
                ]
            }
        });
        assert_eq!(strip_tbrain_hooks_from_json(&mut doc), 2);
        assert_eq!(doc["hooks"]["SessionStart"], json!([group_with_orca]));

        apply_codex_tbrain_hooks(&mut doc, "C:/new/tbrain.exe");
        assert_eq!(doc["hooks"]["SessionStart"][0], group_with_orca);
        assert_eq!(doc["hooks"]["SessionStart"][1]["hooks"][0]["command"],
            "\"C:/new/tbrain.exe\" hook --host codex --event session_start");
        let connected = doc.clone();
        apply_codex_tbrain_hooks(&mut doc, "C:/new/tbrain.exe");
        assert_eq!(doc, connected);
    }

    #[test]
    fn dsh_strip_preserves_an_unclosed_block_and_the_rest_of_the_file() {
        let unclosed = "# >>> tbrain-v2-hook >>>\r\n- insert:\r\n    - id: orca";
        let before = "- insert:\r\n    - id: other\r\n";
        let closed = "# >>> tbrain-v2-hook >>>\r\n- insert:\r\n    - id: tbrain-v2-hook\r\n# <<< tbrain-v2-hook <<<\r\n";
        let expected = format!("{before}{unclosed}");
        assert_eq!(strip_tbrain_block_from_dsh_yaml(&expected), expected);
        assert_eq!(strip_tbrain_block_from_dsh_yaml(&format!("{before}{closed}{unclosed}")), expected);
    }

    #[test]
    fn a_pi_extension_from_an_older_version_is_stale() {
        let dir = tempfile::tempdir().unwrap();
        let (exe, ext) = (dir.path().join("tbrain.exe"), dir.path().join("tbrain-v2.ts"));
        fs::write(&exe, "").unwrap();
        let current = pi_extension_source(&exe.display().to_string());
        for (text, status) in [(current.clone(), "connected"), (current.replace("message_end", "x"), "stale")] {
            fs::write(&ext, text).unwrap();
            let st = HostStatus {
                host: "pi".into(),
                display_name: "Pi".into(),
                connected: true,
                status: "connected".into(),
                detail: String::new(),
                reload_hint: String::new(),
                config_paths: vec![ext.display().to_string()],
            };
            assert_eq!(mark_stale_exe(st, &exe).status, status);
        }
    }
}
