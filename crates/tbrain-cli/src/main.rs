use anyhow::Result;
use clap::{Parser, Subcommand};
use serde_json::Value;
use std::io::{self, Read};
use std::path::PathBuf;
use tbrain_core::config::{load_config, save_config};
use tbrain_core::contract::write_default_contract;
use tbrain_core::dream::{run_dream_all, test_llm_connection, DreamOptions};
use tbrain_core::flag::{record_flag, FlagRequest};
use tbrain_core::hook::handle_hook;
use tbrain_core::hosts::{connect_host, disconnect_host, status_all, ALL_HOSTS};
use tbrain_core::rules::{render_rules_text, resolve_effective_rules};
use tbrain_core::scheduler::{query_windows_schedule, sync_windows_schedule};
use tbrain_core::storage::{ChangeKind, ProjectStore};
use tbrain_core::verify::{
    approve_ratchet, install_git_pre_commit, remove_git_pre_commit, resolve_project_and_repo,
    run_verify,
};

#[derive(Parser)]
#[command(name = "tbrain", version, about = "Tbrain V2 · 纯 Rust 极简本地记忆外挂")]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// 宿主 Hook 入口（读取 stdin JSON，输出宿主消费 JSON）
    Hook {
        #[arg(long)]
        host: String,
        #[arg(long)]
        event: String,
    },
    /// 确定性变更打标（冲突 / 新增长期规则 / 撤销），立即可见
    Flag {
        #[arg(long)]
        project: String,
        #[arg(long, default_value = "conflict")]
        kind: String,
        #[arg(long)]
        host_key: Option<String>,
        #[arg(long)]
        round: Option<u32>,
        #[arg(long)]
        target_rule: Option<String>,
        #[arg(long)]
        note: Option<String>,
    },
    /// 手动或定时触发内置 Dreaming 微代理
    Dream {
        #[arg(long)]
        project: Option<String>,
        #[arg(long)]
        force: bool,
        #[arg(long)]
        json: bool,
    },
    /// 接通指定宿主（antigravity / codex / claude / pi / dsh / all）
    Connect { host: String },
    /// 清爽断开指定宿主（仅移除 Tbrain 块，零残留）
    Disconnect { host: String },
    /// 查看五端接入状态与定时任务状态
    Status {
        #[arg(long)]
        json: bool,
    },
    /// 管理项目目录映射
    Project {
        #[command(subcommand)]
        action: ProjectAction,
    },
    /// 查看或配置模型与记忆根目录
    Config {
        #[arg(long)]
        memory_root: Option<String>,
        #[arg(long)]
        base_url: Option<String>,
        #[arg(long)]
        api_key: Option<String>,
        #[arg(long)]
        model: Option<String>,
        #[arg(long)]
        test_llm: bool,
    },
    /// 同步或查询 Windows 夜间定时整理任务
    Schedule {
        #[arg(long)]
        enable: Option<bool>,
        #[arg(long)]
        time: Option<String>,
        #[arg(long)]
        run_on_boot: Option<bool>,
    },
    /// 查看某项目的长期规则与待合并变更
    Inspect {
        project: String,
        #[arg(long)]
        json: bool,
    },
    /// 确定性查询当前已仲裁规则、硬门禁与 Git 改动命中的用户功能
    Rules {
        #[arg(long)]
        project: String,
        #[arg(long)]
        cwd: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// 运行确定性门禁、结构防长歪扫描与单向棘轮验货，生成验货证据单
    Verify {
        #[arg(long)]
        project: String,
        #[arg(long)]
        cwd: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// 在项目仓库初始化 .tbrain/contract.toml 模板
    InitContract {
        #[arg(long)]
        project: String,
        #[arg(long)]
        cwd: Option<String>,
    },
    /// 棘轮人工批准（仅在用户故意删减或放宽旧门禁时使用）
    Ratchet {
        #[command(subcommand)]
        action: RatchetAction,
    },
    /// 可选：为指定项目仓库安装或清爽卸载 Git pre-commit 门禁钩子
    Gate {
        #[command(subcommand)]
        action: GateAction,
    },
}

#[derive(Subcommand)]
enum RatchetAction {
    Approve {
        #[arg(long)]
        project: String,
        #[arg(long)]
        cwd: Option<String>,
    },
}

#[derive(Subcommand)]
enum GateAction {
    Install {
        #[arg(long)]
        project: String,
        #[arg(long)]
        cwd: Option<String>,
    },
    Remove {
        #[arg(long)]
        project: String,
        #[arg(long)]
        cwd: Option<String>,
    },
}

#[derive(Subcommand)]
enum ProjectAction {
    List,
    Add {
        name: String,
        #[arg(required = true)]
        paths: Vec<String>,
    },
    Remove {
        id_or_name: String,
    },
}

fn current_exe() -> PathBuf {
    std::env::current_exe().unwrap_or_else(|_| PathBuf::from("tbrain.exe"))
}

fn main() {
    if let Err(e) = run() {
        eprintln!("错误: {e:#}");
        std::process::exit(1);
    }
}

fn run() -> Result<()> {
    let cli = Cli::parse();
    match cli.command {
        Commands::Hook { host, event } => {
            let mut input = String::new();
            let _ = io::stdin().read_to_string(&mut input);
            let payload: Value = serde_json::from_str(input.trim()).unwrap_or_else(|_| Value::Object(Default::default()));
            let cfg = load_config().unwrap_or_default();
            let out = handle_hook(&cfg, &host, &event, &payload).unwrap_or_else(|_| serde_json::json!({}));
            println!("{}", serde_json::to_string(&out)?);
        }
        Commands::Flag {
            project,
            kind,
            host_key,
            round,
            target_rule,
            note,
        } => {
            let cfg = load_config()?;
            let change_kind = match kind.to_ascii_lowercase().as_str() {
                "new" | "new_rule" => ChangeKind::NewRule,
                "revoke" | "delete" => ChangeKind::Revoke,
                _ => ChangeKind::Conflict,
            };
            let chg = record_flag(
                &cfg,
                FlagRequest {
                    project_id: project,
                    kind: change_kind,
                    host_key,
                    round_override: round,
                    target_rule,
                    note,
                },
            )?;
            println!("{}", serde_json::to_string_pretty(&chg)?);
        }
        Commands::Dream {
            project,
            force,
            json,
        } => {
            let cfg = load_config()?;
            let opts = DreamOptions {
                project_id: project,
                force,
                ..Default::default()
            };
            let reports = run_dream_all(&cfg, &opts, |ev| {
                if !json {
                    eprintln!("[{:>3}%] {}", ev.percent, ev.message);
                }
            })?;
            println!("{}", serde_json::to_string_pretty(&reports)?);
        }
        Commands::Connect { host } => {
            let exe = current_exe();
            if host.eq_ignore_ascii_case("all") {
                let mut res = Vec::new();
                for h in ALL_HOSTS {
                    res.push(connect_host(h, &exe)?);
                }
                println!("{}", serde_json::to_string_pretty(&res)?);
            } else {
                let res = connect_host(&host, &exe)?;
                println!("{}", serde_json::to_string_pretty(&res)?);
            }
        }
        Commands::Disconnect { host } => {
            if host.eq_ignore_ascii_case("all") {
                let mut res = Vec::new();
                for h in ALL_HOSTS {
                    res.push(disconnect_host(h)?);
                }
                println!("{}", serde_json::to_string_pretty(&res)?);
            } else {
                let res = disconnect_host(&host)?;
                println!("{}", serde_json::to_string_pretty(&res)?);
            }
        }
        Commands::Status { json } => {
            let exe = current_exe();
            let hosts = status_all(&exe);
            let sched = query_windows_schedule();
            let cfg = load_config()?;
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "version": tbrain_core::VERSION,
                        "memory_root": cfg.memory_root,
                        "projects": cfg.projects.len(),
                        "hosts": hosts,
                        "schedule": sched
                    }))?
                );
            } else {
                println!("Tbrain V2 ({})", tbrain_core::VERSION);
                println!("记忆根目录: {}", cfg.memory_root.display());
                println!("定时整理: {}", sched.detail);
                for h in hosts {
                    let mark = if h.connected { "[已接通]" } else { "[已断开]" };
                    println!("  {} {} - {}", mark, h.display_name, h.detail);
                }
            }
        }
        Commands::Project { action } => {
            let mut cfg = load_config()?;
            match action {
                ProjectAction::List => {
                    println!("{}", serde_json::to_string_pretty(&cfg.projects)?);
                }
                ProjectAction::Add { name, paths } => {
                    let proj = cfg.upsert_project(name, paths);
                    save_config(&cfg)?;
                    let store = ProjectStore::new(&cfg.memory_root, &proj.id, &proj.name);
                    store.ensure_initialized()?;
                    println!("{}", serde_json::to_string_pretty(&proj)?);
                }
                ProjectAction::Remove { id_or_name } => {
                    let removed = cfg.remove_project(&id_or_name);
                    save_config(&cfg)?;
                    println!("{}", serde_json::json!({ "removed": removed }));
                }
            }
        }
        Commands::Config {
            memory_root,
            base_url,
            api_key,
            model,
            test_llm,
        } => {
            let mut cfg = load_config()?;
            let mut changed = false;
            if let Some(m) = memory_root {
                cfg.memory_root = PathBuf::from(m);
                changed = true;
            }
            if let Some(u) = base_url {
                cfg.llm.base_url = u;
                changed = true;
            }
            if let Some(k) = api_key {
                cfg.llm.api_key = k;
                changed = true;
            }
            if let Some(m) = model {
                cfg.llm.model = m;
                changed = true;
            }
            if changed {
                save_config(&cfg)?;
            }
            if test_llm {
                let msg = test_llm_connection(&cfg.llm)?;
                println!("{}", serde_json::json!({ "ok": true, "message": msg }));
            } else {
                println!("{}", serde_json::to_string_pretty(&cfg)?);
            }
        }
        Commands::Schedule {
            enable,
            time,
            run_on_boot,
        } => {
            let mut cfg = load_config()?;
            if let Some(e) = enable {
                cfg.dream_schedule.enabled = e;
            }
            if let Some(t) = time {
                cfg.dream_schedule.time = t;
            }
            if let Some(b) = run_on_boot {
                cfg.dream_schedule.run_on_boot = b;
            }
            save_config(&cfg)?;
            let status = sync_windows_schedule(&current_exe(), &cfg.dream_schedule)?;
            println!("{}", serde_json::to_string_pretty(&status)?);
        }
        Commands::Inspect { project, json } => {
            let cfg = load_config()?;
            let proj = cfg
                .projects
                .iter()
                .find(|p| p.id == project || p.name.eq_ignore_ascii_case(&project))
                .ok_or_else(|| anyhow::anyhow!("未找到项目: {}", project))?;
            let store = ProjectStore::new(&cfg.memory_root, &proj.id, &proj.name);
            store.ensure_initialized()?;
            let meta = store.load_index_meta()?;
            let pending = store.load_pending()?;
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "project": proj,
                        "index_path": store.index_path(),
                        "rules": meta.rules,
                        "pending": pending,
                        "sessions": meta.sessions
                    }))?
                );
            } else {
                println!("{}", std::fs::read_to_string(store.index_path())?);
            }
        }
        Commands::Rules { project, cwd, json } => {
            let cfg = load_config()?;
            let cwd_path = cwd.as_deref().map(std::path::Path::new);
            let report = resolve_effective_rules(&cfg, &project, cwd_path)?;
            if json {
                println!("{}", serde_json::to_string_pretty(&report)?);
            } else {
                print!("{}", render_rules_text(&report));
            }
        }
        Commands::Verify { project, cwd, json } => {
            let cfg = load_config()?;
            let cwd_path = cwd.as_deref().map(std::path::Path::new);
            let artifact = run_verify(&cfg, &project, cwd_path)?;
            if json {
                println!("{}", serde_json::to_string_pretty(&artifact)?);
            } else {
                println!("{}", std::fs::read_to_string(&artifact.artifact_path)?);
            }
            if !artifact.passed {
                std::process::exit(1);
            }
        }
        Commands::InitContract { project, cwd } => {
            let cfg = load_config()?;
            let cwd_path = cwd.as_deref().map(std::path::Path::new);
            let (proj, repo_dir) = resolve_project_and_repo(&cfg, &project, cwd_path)?;
            let path = write_default_contract(&repo_dir, &proj.name)?;
            println!("{}", serde_json::json!({ "ok": true, "path": path }));
        }
        Commands::Ratchet { action } => {
            let cfg = load_config()?;
            match action {
                RatchetAction::Approve { project, cwd } => {
                    let cwd_path = cwd.as_deref().map(std::path::Path::new);
                    let next = approve_ratchet(&cfg, &project, cwd_path)?;
                    println!("{}", serde_json::to_string_pretty(&next)?);
                }
            }
        }
        Commands::Gate { action } => {
            let cfg = load_config()?;
            match action {
                GateAction::Install { project, cwd } => {
                    let cwd_path = cwd.as_deref().map(std::path::Path::new);
                    let (proj, repo_dir) = resolve_project_and_repo(&cfg, &project, cwd_path)?;
                    let p = install_git_pre_commit(&repo_dir, &current_exe(), &proj.id)?;
                    println!("{}", serde_json::json!({ "ok": true, "hook": p }));
                }
                GateAction::Remove { project, cwd } => {
                    let cwd_path = cwd.as_deref().map(std::path::Path::new);
                    let (_proj, repo_dir) = resolve_project_and_repo(&cfg, &project, cwd_path)?;
                    let removed = remove_git_pre_commit(&repo_dir)?;
                    println!("{}", serde_json::json!({ "ok": true, "removed": removed }));
                }
            }
        }
    }
    Ok(())
}
