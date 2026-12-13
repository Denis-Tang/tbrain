#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::process::Command;
use tauri::{AppHandle, Emitter, Manager};
use tauri_plugin_updater::UpdaterExt;
use tbrain_core::contract::{contract_path, write_default_contract, GitSnapshot};
use tbrain_core::config::{load_config, save_config, ProjectConfig, TbrainConfig};
use tbrain_core::hosts::{
    connect_host, disconnect_host, status_all, HostActionResult, HostStatus, ALL_HOSTS,
};
use tbrain_core::rules::{
    effective_rules, resolve_governance, resolve_memory_rules, EffectiveRule, MemoryRules,
};
use tbrain_core::storage::{ProjectStore, SessionIndexEntry};
use tbrain_core::verify::{
    approve_ratchet, resolve_project_and_repo, run_verify, RatchetState,
    VerificationArtifact,
};

#[derive(Debug, Clone, Serialize, Deserialize)]
struct OverviewPayload {
    version: String,
    cli_exe: String,
    config: TbrainConfig,
    hosts: Vec<HostStatus>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ProjectMemoryView {
    project: ProjectConfig,
    memory_dir: String,
    index_path: String,
    rules: Vec<EffectiveRule>,
    sessions: Vec<SessionIndexEntry>,
    contract_present: bool,
    git: GitSnapshot,
    latest_verify: Option<VerificationArtifact>,
}

fn resolve_cli_exe() -> PathBuf {
    if let Ok(cur) = std::env::current_exe() {
        if let Some(dir) = cur.parent() {
            let sibling = dir.join("tbrain.exe");
            if sibling.exists() {
                return sibling;
            }
        }
        return cur;
    }
    PathBuf::from("tbrain.exe")
}

fn build_overview_fast() -> Result<OverviewPayload, String> {
    let cfg = load_config().map_err(|e| e.to_string())?;
    let exe = resolve_cli_exe();
    let hosts = status_all(&exe);
    Ok(OverviewPayload {
        version: tbrain_core::VERSION.to_string(),
        cli_exe: exe.display().to_string(),
        config: cfg,
        hosts,
    })
}

#[tauri::command]
async fn get_overview() -> Result<OverviewPayload, String> {
    tauri::async_runtime::spawn_blocking(build_overview_fast)
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn toggle_host(host: String, connect: bool) -> Result<HostActionResult, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let exe = resolve_cli_exe();
        if connect {
            connect_host(&host, &exe).map_err(|e| e.to_string())
        } else {
            disconnect_host(&host).map_err(|e| e.to_string())
        }
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn disconnect_all_hosts() -> Result<Vec<HostActionResult>, String> {
    tauri::async_runtime::spawn_blocking(|| {
        let mut results = Vec::new();
        for h in ALL_HOSTS {
            results.push(disconnect_host(h).map_err(|e| e.to_string())?);
        }
        Ok(results)
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Re-point hooks of connected-but-stale hosts at the current tbrain.exe
/// (needed after Tbrain is installed to a new location).
#[tauri::command]
async fn repair_hosts() -> Result<Vec<HostActionResult>, String> {
    tauri::async_runtime::spawn_blocking(|| {
        let exe = resolve_cli_exe();
        let mut results = Vec::new();
        for st in status_all(&exe) {
            if st.status == "stale" {
                results.push(connect_host(&st.host, &exe).map_err(|e| e.to_string())?);
            }
        }
        Ok(results)
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Create `.tbrain/contract.toml` template in the project's repo (no-op if it exists).
#[tauri::command]
async fn init_contract(project_id: String) -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let cfg = load_config().map_err(|e| e.to_string())?;
        let (proj, repo_dir) =
            resolve_project_and_repo(&cfg, &project_id, None).map_err(|e| e.to_string())?;
        if !repo_dir.is_dir() {
            return Err(format!(
                "工作目录不存在：{}，请先在项目里改成真实的仓库路径",
                repo_dir.display()
            ));
        }
        if contract_path(&repo_dir).exists() {
            return Ok(contract_path(&repo_dir).display().to_string());
        }
        write_default_contract(&repo_dir, &proj.name)
            .map(|p| p.display().to_string())
            .map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[derive(Debug, Clone, Serialize)]
struct UpdateInfo {
    current_version: String,
    version: String,
    notes: Option<String>,
    date: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
struct UpdateProgress {
    downloaded: u64,
    total: Option<u64>,
}

#[tauri::command]
async fn check_update(app: AppHandle) -> Result<Option<UpdateInfo>, String> {
    let updater = app.updater().map_err(|e| e.to_string())?;
    let update = updater.check().await.map_err(|e| format!("检查更新失败：{e}"))?;
    Ok(update.map(|u| UpdateInfo {
        current_version: u.current_version.clone(),
        version: u.version.clone(),
        notes: u.body.clone(),
        date: u.date.map(|d| d.to_string()),
    }))
}

/// Download, verify signature, run the installer (which closes this app on
/// Windows and relaunches the new version).
#[tauri::command]
async fn install_update(app: AppHandle) -> Result<(), String> {
    let updater = app.updater().map_err(|e| e.to_string())?;
    let Some(update) = updater.check().await.map_err(|e| format!("检查更新失败：{e}"))? else {
        return Err("已经是最新版本".into());
    };
    let emitter = app.clone();
    let mut downloaded: u64 = 0;
    update
        .download_and_install(
            move |chunk, total| {
                downloaded += chunk as u64;
                let _ = emitter.emit("update-progress", UpdateProgress { downloaded, total });
            },
            || {},
        )
        .await
        .map_err(|e| format!("安装更新失败：{e}"))?;
    app.restart();
}

#[tauri::command]
async fn get_project_memory(project_id: String) -> Result<ProjectMemoryView, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let cfg = load_config().map_err(|e| e.to_string())?;
        let memory = resolve_memory_rules(&cfg, &project_id).map_err(|e| e.to_string())?;
        Ok(build_project_view(&cfg, memory))
    })
    .await
    .map_err(|e| e.to_string())?
}

fn build_project_view(cfg: &TbrainConfig, memory: MemoryRules) -> ProjectMemoryView {
    let proj = memory.project;
    let store = ProjectStore::new(&cfg.memory_root, &proj.id, &proj.name);
    let gov = proj
        .paths
        .first()
        .filter(|path| !path.is_empty() && contract_path(path.as_ref()).is_file())
        .and_then(|_| resolve_governance(cfg, &proj.id, None).ok())
        .filter(|gov| gov.contract.is_some())
        .unwrap_or_default();
    ProjectMemoryView {
        project: proj,
        memory_dir: store.root.display().to_string(),
        index_path: store.index_path().display().to_string(),
        rules: effective_rules(&memory.rules, gov.contract.as_ref()),
        sessions: memory.sessions,
        contract_present: gov.contract.is_some(),
        git: gov.git,
        latest_verify: gov.latest_verify,
    }
}

#[tauri::command]
async fn run_project_verify(project_id: String) -> Result<VerificationArtifact, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let cfg = load_config().map_err(|e| e.to_string())?;
        run_verify(&cfg, &project_id, None).map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn approve_project_ratchet(project_id: String) -> Result<RatchetState, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let cfg = load_config().map_err(|e| e.to_string())?;
        approve_ratchet(&cfg, &project_id, None).map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn save_settings(new_config: TbrainConfig) -> Result<TbrainConfig, String> {
    tauri::async_runtime::spawn_blocking(move || {
        save_config(&new_config).map_err(|e| e.to_string())?;
        for proj in &new_config.projects {
            let store = ProjectStore::new(&new_config.memory_root, &proj.id, &proj.name);
            let _ = store.ensure_initialized();
        }
        Ok(new_config)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn add_project(name: String, path: String) -> Result<TbrainConfig, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let mut cfg = load_config().map_err(|e| e.to_string())?;
        let proj = cfg.upsert_project(name, vec![path]);
        save_config(&cfg).map_err(|e| e.to_string())?;
        let store = ProjectStore::new(&cfg.memory_root, &proj.id, &proj.name);
        store.ensure_initialized().map_err(|e| e.to_string())?;
        Ok(cfg)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn remove_project(id_or_name: String) -> Result<TbrainConfig, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let mut cfg = load_config().map_err(|e| e.to_string())?;
        cfg.remove_project(&id_or_name);
        save_config(&cfg).map_err(|e| e.to_string())?;
        Ok(cfg)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn pick_folder(initial: Option<String>) -> Result<Option<String>, String> {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let result =
            tauri::async_runtime::spawn_blocking(move || -> Result<Option<String>, String> {
                let init_escaped = initial.unwrap_or_default().replace('\'', "''");
                let ps_script = format!(
                    "[Console]::OutputEncoding = [System.Text.Encoding]::UTF8; \
                     Add-Type -AssemblyName System.Windows.Forms; \
                     $d = New-Object System.Windows.Forms.FolderBrowserDialog; \
                     $d.ShowNewFolderButton = $true; \
                     $d.UseDescriptionForTitle = $true; \
                     $d.Description = '选择目录'; \
                     $init = '{init_escaped}'; \
                     if ($init -and (Test-Path -LiteralPath $init)) {{ $d.SelectedPath = $init }}; \
                     if ($d.ShowDialog() -eq [System.Windows.Forms.DialogResult]::OK) {{ [Console]::Out.Write($d.SelectedPath) }}"
                );
                let output = Command::new("powershell")
                    .args(["-NoProfile", "-STA", "-Command", &ps_script])
                    .creation_flags(CREATE_NO_WINDOW)
                    .output()
                    .map_err(|e| e.to_string())?;
                let path = String::from_utf8_lossy(&output.stdout).trim().to_string();
                if path.is_empty() {
                    Ok(None)
                } else {
                    Ok(Some(path))
                }
            })
            .await
            .map_err(|e| e.to_string())??;
        return Ok(result);
    }
    #[cfg(not(windows))]
    {
        let _ = initial;
        Ok(None)
    }
}

#[tauri::command]
async fn open_path(path: String) -> Result<(), String> {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        tauri::async_runtime::spawn_blocking(move || -> Result<(), String> {
            let p = PathBuf::from(&path);
            if p.is_dir() {
                Command::new("explorer.exe")
                    .arg(&path)
                    .spawn()
                    .map_err(|e| e.to_string())?;
            } else {
                Command::new("cmd")
                    .args(["/C", "start", "", &path])
                    .creation_flags(CREATE_NO_WINDOW)
                    .spawn()
                    .map_err(|e| e.to_string())?;
            }
            Ok(())
        })
        .await
        .map_err(|e| e.to_string())??;
    }
    Ok(())
}

fn main() {
    tauri::Builder::default()
        // Must be registered first: a second launch focuses the existing window and exits.
        .plugin(tauri_plugin_single_instance::init(|app, _argv, _cwd| {
            if let Some(win) = app.get_webview_window("main") {
                let _ = win.show();
                let _ = win.unminimize();
                let _ = win.set_focus();
            }
        }))
        .plugin(tauri_plugin_updater::Builder::new().build())
        .invoke_handler(tauri::generate_handler![
            get_overview,
            toggle_host,
            disconnect_all_hosts,
            repair_hosts,
            init_contract,
            check_update,
            install_update,
            get_project_memory,
            run_project_verify,
            approve_project_ratchet,
            save_settings,
            add_project,
            remove_project,
            pick_folder,
            open_path,
        ])
        .run(tauri::generate_context!())
        .expect("启动 Tbrain V2 桌面工作台失败");
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    #[test]
    fn project_view_lists_rules_read_only_without_repo() {
        let mut cfg = TbrainConfig {
            memory_root: std::env::temp_dir(),
            ..Default::default()
        };
        let project = cfg.upsert_project("Demo".into(), vec![]);
        let memory: MemoryRules = serde_json::from_value(serde_json::json!({
            "project": project, "sessions": [],
            "rules": [{
                "id":"R1","text":"禁止外部 API","source_ref":"sessions/a.md#U1",
                "updated_at":"2026-01-01","version":2,"level":"constraint"
            }]
        })).unwrap();
        let view = serde_json::to_value(build_project_view(&cfg, memory)).unwrap();
        assert_eq!(view["memory_dir"], cfg.memory_root.join("demo").to_string_lossy().as_ref());
        assert_eq!(view["contract_present"], false);
        assert!(view["latest_verify"].is_null());
        assert_eq!(view["rules"][0]["text"], "v2 · 硬约束 · 全项目 · 禁止外部 API");
        assert!(view.get("candidate_rules").is_none() && view.get("pending").is_none());
    }

    #[test]
    fn fast_overview_runs_without_blocking_subprocesses() {
        let start = Instant::now();
        let res = build_overview_fast();
        let elapsed = start.elapsed();
        assert!(res.is_ok(), "build_overview_fast failed: {:?}", res.err());
        let payload = res.unwrap();
        assert_eq!(payload.hosts.len(), ALL_HOSTS.len());
        assert!(
            elapsed.as_millis() < 500,
            "build_overview_fast took too long: {}ms",
            elapsed.as_millis()
        );
    }
}
