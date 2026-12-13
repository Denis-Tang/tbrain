use std::fs;
use std::path::{Path, PathBuf};
use tbrain_core::config::{ProjectConfig, RolePolicy, TbrainConfig};
use tbrain_core::hook::handle_hook;
use tbrain_core::storage::{read_and_parse_session, ProjectStore};

/// A main worktree at `root/app` and a linked worktree `root/app-v2` on branch `feat/v2`.
fn repo_with_linked_worktree(root: &Path) -> (PathBuf, PathBuf) {
    let main = root.join("app");
    let admin = main.join(".git").join("worktrees").join("app-v2");
    fs::create_dir_all(&admin).unwrap();
    fs::write(main.join(".git").join("HEAD"), "ref: refs/heads/main\n").unwrap();
    fs::write(admin.join("commondir"), "../..\n").unwrap();
    fs::write(admin.join("HEAD"), "ref: refs/heads/feat/v2\n").unwrap();
    let linked = root.join("app-v2");
    fs::create_dir_all(linked.join("src")).unwrap();
    fs::write(linked.join(".git"), format!("gitdir: {}\n", admin.display())).unwrap();
    (main, linked)
}

// MEMORY_RULES S15
#[test]
fn prompt_from_a_sibling_worktree_is_recorded_with_its_worktree_and_branch() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let (main, linked) = repo_with_linked_worktree(&root);
    let project = ProjectConfig {
        id: "app".into(),
        name: "App".into(),
        paths: vec![main.display().to_string()],
    };
    let memory_root = root.join("memory");
    let store = ProjectStore::new(&memory_root, &project.id, &project.name);
    let cfg = TbrainConfig {
        memory_root,
        projects: vec![project],
        role_policy: RolePolicy { ignore_subprocesses: false, ..Default::default() },
        ..Default::default()
    };

    let payload = serde_json::json!({
        "cwd": linked.join("src").display().to_string(),
        "session_id": "s1",
        "timestamp": "2026-12-13T09:00:00Z",
        "prompt": "以后这个项目都用 pwsh",
    });
    handle_hook(&cfg, "codex", "user_prompt", &payload).unwrap();

    let state = store.load_active_state().unwrap();
    let rec = &state.by_host_key["codex:s1"];
    let expected = tbrain_core::gitinfo::display_path(&linked);
    assert_eq!(rec.worktree.as_deref(), Some(expected.as_str()));
    let session = read_and_parse_session(&store.root.join(&rec.session_rel_path)).unwrap();
    assert_eq!(session.worktree, expected);
    assert_eq!(session.branch, "feat/v2");
    assert_eq!(session.blocks.len(), 1);
    assert_eq!(session.blocks[0].content, "以后这个项目都用 pwsh");
}

#[test]
fn an_empty_first_event_does_not_create_a_session() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let (main, _) = repo_with_linked_worktree(&root);
    let project = ProjectConfig { id: "app".into(), name: "App".into(), paths: vec![main.display().to_string()] };
    let memory_root = root.join("memory");
    let store = ProjectStore::new(&memory_root, &project.id, &project.name);
    let cfg = TbrainConfig {
        memory_root,
        projects: vec![project],
        role_policy: RolePolicy { ignore_subprocesses: false, ..Default::default() },
        ..Default::default()
    };
    let cwd = main.display().to_string();
    for event in ["user_prompt", "stop"] {
        let payload = serde_json::json!({"cwd": cwd, "session_id": "s1", "prompt": ""});
        handle_hook(&cfg, "codex", event, &payload).unwrap();
    }
    assert!(store.load_active_state().unwrap().by_host_key.is_empty());
}
