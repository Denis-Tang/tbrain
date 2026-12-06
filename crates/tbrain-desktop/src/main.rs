#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use tauri::{AppHandle, Emitter, State};
use tbrain_core::config::{load_config, save_config, ProjectConfig, TbrainConfig};
use tbrain_core::dream::{
    run_dream_all, test_llm_connection, DreamOptions, DreamProgressEvent, DreamProjectReport,
};
use tbrain_core::hosts::{connect_host, disconnect_host, status_all, HostActionResult, HostStatus, ALL_HOSTS};
use tbrain_core::rules::{resolve_effective_rules, EffectiveRulesReport};
use tbrain_core::scheduler::{query_windows_schedule, sync_windows_schedule, ScheduleStatus};
use tbrain_core::storage::{LongTermRule, PendingChange, ProjectStore, SessionIndexEntry};
use tbrain_core::verify::{
    approve_ratchet, load_latest_verify, run_verify, RatchetState, VerificationArtifact,
};

struct AppState {
    dream_running: Arc<AtomicBool>,
    dream_cancel: Mutex<Option<Arc<AtomicBool>>>,
    last_reports: Mutex<Vec<DreamProjectReport>>,
}

impl Default for AppState {
    fn default() -> Self {
        Self {
            dream_running: Arc::new(AtomicBool::new(false)),
            dream_cancel: Mutex::new(None),
            last_reports: Mutex::new(Vec::new()),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct OverviewPayload {
    version: String,
    cli_exe: String,
    config: TbrainConfig,
    hosts: Vec<HostStatus>,
    schedule: ScheduleStatus,
    dream_running: bool,
    last_reports: Vec<DreamProjectReport>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ProjectMemoryView {
    project: ProjectConfig,
    memory_dir: String,
    index_path: String,
    rules: Vec<LongTermRule>,
    pending: Vec<PendingChange>,
    sessions: Vec<SessionIndexEntry>,
    effective: EffectiveRulesReport,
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

#[tauri::command]
fn get_overview(state: State<'_, AppState>) -> Result<OverviewPayload, String> {
    let cfg = load_config().map_err(|e| e.to_string())?;
    let exe = resolve_cli_exe();
    let hosts = status_all(&exe);
    let schedule = query_windows_schedule();
    let last_reports = state
        .last_reports
        .lock()
        .map(|g| g.clone())
        .unwrap_or_default();
    Ok(OverviewPayload {
        version: tbrain_core::VERSION.to_string(),
        cli_exe: exe.display().to_string(),
        config: cfg,
        hosts,
        schedule,
        dream_running: state.dream_running.load(Ordering::Relaxed),
        last_reports,
    })
}

#[tauri::command]
fn toggle_host(host: String, connect: bool) -> Result<HostActionResult, String> {
    let exe = resolve_cli_exe();
    if connect {
        connect_host(&host, &exe).map_err(|e| e.to_string())
    } else {
        disconnect_host(&host).map_err(|e| e.to_string())
    }
}

#[tauri::command]
fn disconnect_all_hosts() -> Result<Vec<HostActionResult>, String> {
    let mut results = Vec::new();
    for h in ALL_HOSTS {
        results.push(disconnect_host(h).map_err(|e| e.to_string())?);
    }
    Ok(results)
}

#[tauri::command]
fn get_project_memory(project_id: String) -> Result<ProjectMemoryView, String> {
    let cfg = load_config().map_err(|e| e.to_string())?;
    let proj = cfg
        .projects
        .iter()
        .find(|p| p.id == project_id)
        .cloned()
        .ok_or_else(|| format!("未找到项目: {}", project_id))?;
    let store = ProjectStore::new(&cfg.memory_root, &proj.id, &proj.name);
    store.ensure_initialized().map_err(|e| e.to_string())?;
    let meta = store.load_index_meta().map_err(|e| e.to_string())?;
    let pending = store.load_pending().map_err(|e| e.to_string())?;
    let effective = resolve_effective_rules(&cfg, &proj.id, None).map_err(|e| e.to_string())?;
    let latest_verify = load_latest_verify(&store);
    Ok(ProjectMemoryView {
        project: proj,
        memory_dir: store.root.display().to_string(),
        index_path: store.index_path().display().to_string(),
        rules: meta.rules,
        pending,
        sessions: meta.sessions,
        effective,
        latest_verify,
    })
}

#[tauri::command]
fn run_project_verify(project_id: String) -> Result<VerificationArtifact, String> {
    let cfg = load_config().map_err(|e| e.to_string())?;
    run_verify(&cfg, &project_id, None).map_err(|e| e.to_string())
}

#[tauri::command]
fn approve_project_ratchet(project_id: String) -> Result<RatchetState, String> {
    let cfg = load_config().map_err(|e| e.to_string())?;
    approve_ratchet(&cfg, &project_id, None).map_err(|e| e.to_string())
}

#[tauri::command]
fn save_settings(new_config: TbrainConfig) -> Result<TbrainConfig, String> {
    save_config(&new_config).map_err(|e| e.to_string())?;
    for proj in &new_config.projects {
        let store = ProjectStore::new(&new_config.memory_root, &proj.id, &proj.name);
        let _ = store.ensure_initialized();
    }
    Ok(new_config)
}

#[tauri::command]
fn add_project(name: String, path: String) -> Result<TbrainConfig, String> {
    let mut cfg = load_config().map_err(|e| e.to_string())?;
    let proj = cfg.upsert_project(name, vec![path]);
    save_config(&cfg).map_err(|e| e.to_string())?;
    let store = ProjectStore::new(&cfg.memory_root, &proj.id, &proj.name);
    store.ensure_initialized().map_err(|e| e.to_string())?;
    Ok(cfg)
}

#[tauri::command]
fn remove_project(id_or_name: String) -> Result<TbrainConfig, String> {
    let mut cfg = load_config().map_err(|e| e.to_string())?;
    cfg.remove_project(&id_or_name);
    save_config(&cfg).map_err(|e| e.to_string())?;
    Ok(cfg)
}

#[tauri::command]
fn test_llm() -> Result<String, String> {
    let cfg = load_config().map_err(|e| e.to_string())?;
    test_llm_connection(&cfg.llm).map_err(|e| e.to_string())
}

#[tauri::command]
fn sync_schedule(enabled: bool, time: String, run_on_boot: bool) -> Result<ScheduleStatus, String> {
    let mut cfg = load_config().map_err(|e| e.to_string())?;
    cfg.dream_schedule.enabled = enabled;
    cfg.dream_schedule.time = time;
    cfg.dream_schedule.run_on_boot = run_on_boot;
    save_config(&cfg).map_err(|e| e.to_string())?;
    sync_windows_schedule(&resolve_cli_exe(), &cfg.dream_schedule).map_err(|e| e.to_string())
}

#[tauri::command]
fn start_dream(
    app: AppHandle,
    state: State<'_, AppState>,
    project_id: Option<String>,
    force: bool,
) -> Result<(), String> {
    if state
        .dream_running
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        return Err("Dreaming 正在运行中，请稍候或先中止".into());
    }

    let cfg = load_config().map_err(|e| {
        state.dream_running.store(false, Ordering::SeqCst);
        e.to_string()
    })?;

    let cancel = Arc::new(AtomicBool::new(false));
    if let Ok(mut guard) = state.dream_cancel.lock() {
        *guard = Some(cancel.clone());
    }

    let running_flag = state.dream_running.clone();
    let app_clone = app.clone();

    std::thread::spawn(move || {
        let opts = DreamOptions {
            project_id,
            force,
            cancel,
        };
        let res = run_dream_all(&cfg, &opts, |ev| {
            let _ = app_clone.emit("dream-progress", &ev);
        });
        match res {
            Ok(reports) => {
                let _ = app_clone.emit("dream-finished", &reports);
            }
            Err(e) => {
                let _ = app_clone.emit(
                    "dream-progress",
                    &DreamProgressEvent {
                        stage: "error".into(),
                        percent: 100,
                        project_id: String::new(),
                        project_name: String::new(),
                        message: format!("整理中断：{}", e),
                        done: true,
                        error: Some(e.to_string()),
                    },
                );
            }
        }
        running_flag.store(false, Ordering::SeqCst);
    });

    Ok(())
}

#[tauri::command]
fn cancel_dream(state: State<'_, AppState>) -> Result<(), String> {
    if let Ok(guard) = state.dream_cancel.lock() {
        if let Some(flag) = guard.as_ref() {
            flag.store(true, Ordering::SeqCst);
        }
    }
    Ok(())
}

#[tauri::command]
fn open_path(path: String) -> Result<(), String> {
    #[cfg(windows)]
    {
        let p = PathBuf::from(&path);
        if p.is_dir() {
            Command::new("explorer.exe")
                .arg(&path)
                .spawn()
                .map_err(|e| e.to_string())?;
        } else {
            Command::new("cmd")
                .args(["/C", "start", "", &path])
                .spawn()
                .map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}

fn main() {
    tauri::Builder::default()
        .manage(AppState::default())
        .invoke_handler(tauri::generate_handler![
            get_overview,
            toggle_host,
            disconnect_all_hosts,
            get_project_memory,
            run_project_verify,
            approve_project_ratchet,
            save_settings,
            add_project,
            remove_project,
            test_llm,
            sync_schedule,
            start_dream,
            cancel_dream,
            open_path,
        ])
        .run(tauri::generate_context!())
        .expect("启动 Tbrain V2 桌面工作台失败");
}
