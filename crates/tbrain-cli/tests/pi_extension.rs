//! Runs the generated Pi extension under Node against the real binary, with Pi's documented
//! event order. Until 2.7.1 every message sent while the agent worked was lost.
use std::fs;
use std::path::PathBuf;
use std::process::Command;
use tbrain_core::storage::{read_and_parse_session, ProjectStore};

const DRIVER: &str = r#"
import extension from "./tbrain.mts";
const handlers = {};
extension({ on: (name, fn) => { (handlers[name] ??= []).push(fn); } });
const run = async (id, entries, steps) => {
  const ctx = { cwd: process.argv[2], sessionManager: { getSessionId: () => id, getEntries: () => entries } };
  const out = [];
  for (const [name, ev] of steps) for (const fn of handlers[name] ?? []) out.push(await fn(ev, ctx));
  return out;
};
const user = (text) => ["message_end", { message: { role: "user", content: [{ type: "text", text }] } }];
const agent = (text) => ({ role: "assistant", content: [{ type: "text", text }] });
const start = (prompt) => ["before_agent_start", { messageType: "user", prompt }];
const turn = [
  ["session_start", {}],
  start("把地图做得更细"),
  user("把地图做得更细"),
  ["message_end", { message: agent("正在查资料") }],
  user("取消升级兼容性的门禁"),
  user("该听不见的就听不见"),
  ["agent_end", { messages: [agent("正在查资料"), agent("都改好了")] }],
  start("继续"),
  user("继续"),
  ["agent_end", { messages: [agent("好")] }],
];
await run("main", [], turn);
const seen = await run("child", [{ type: "custom", customType: "pi-web:subagent", data: {} }], turn);
console.log(JSON.stringify(seen.filter(Boolean)));
"#;

#[test]
fn every_user_message_is_stored_once_and_subagents_store_nothing() {
    if Command::new("node").arg("--version").output().is_err() {
        eprintln!("skipped: node is not installed");
        return;
    }
    let root = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("pi-extension-{}", std::process::id()));
    let (home, repo, memory) = (root.join("home"), root.join("repo"), root.join("memory"));
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&repo).unwrap();
    let config = serde_json::json!({
        "memory_root": memory,
        "role_policy": {"ignore_subprocesses": false},
        "projects": [{"id": "demo", "name": "Demo", "paths": [repo]}]
    });
    fs::write(home.join("config.json"), config.to_string()).unwrap();
    fs::write(root.join("tbrain.mts"), tbrain_core::hosts::pi_extension_source(env!("CARGO_BIN_EXE_tbrain"))).unwrap();
    fs::write(root.join("driver.mjs"), DRIVER).unwrap();
    let out = Command::new("node")
        .arg(root.join("driver.mjs")).arg(&repo)
        .env("TBRAIN_HOME", &home)
        .env_remove("TBRAIN_ROLE")
        .env_remove("TBRAIN_IGNORE")
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));

    let store = ProjectStore::new(&memory, "demo", "Demo");
    let sessions = store.load_index_meta().unwrap().sessions;
    assert_eq!(sessions.len(), 1, "the subagent opened no session");
    let session = read_and_parse_session(&store.root.join(&sessions[0].raw_rel_path)).unwrap();
    let said: Vec<_> = session.blocks.iter().map(|b| (b.block_id.as_str(), b.content.as_str())).collect();
    assert_eq!(said, [
        ("U1", "把地图做得更细"),
        ("U2", "取消升级兼容性的门禁"),
        ("U3", "该听不见的就听不见"),
        ("A3", "都改好了"),
        ("U4", "继续"),
        ("A4", "好"),
    ]);
    fs::remove_dir_all(root).unwrap();
}
