mod doctor;

use anyhow::Result;
use clap::{Parser, Subcommand};
use serde_json::Value;
use std::fmt::Write as _;
use std::io::{self, Read};
use std::path::PathBuf;
use tbrain_core::config::{config_path, load_config, save_config, TbrainConfig};
use tbrain_core::contract::write_default_contract;
use tbrain_core::dream::{
    ensure_dreaming_enabled, run_dream_all, test_llm_connection, DreamMode, DreamOptions,
};
use tbrain_core::hook::handle_hook;
use tbrain_core::hosts::{connect_host, disconnect_host, status_all, ALL_HOSTS};
use tbrain_core::role::role_and_caller;
use tbrain_core::rules::{render_rules_text, resolve_effective_rules, review_candidate_rule};
use tbrain_core::ruleops::{apply_rule_request, RuleOp, RuleRequest, RuleScope};
use tbrain_core::scheduler::{query_windows_schedule, sync_windows_schedule};
use tbrain_core::search::{
    list_facts, list_sessions, read_memory_batch, search_memory, FactsRequest, ListRequest,
    ReadBatchItem, ReadRequest, SearchRequest,
};
use tbrain_core::storage::{ProjectStore, RuleLevel};
use tbrain_core::usage::{message_kind, summarize, Usage};
use tbrain_core::verify::{
    approve_ratchet, install_git_pre_commit, remove_git_pre_commit, resolve_project_and_repo,
    run_verify,
};

#[derive(Parser)]
#[command(
    name = "tbrain",
    version,
    about = "Tbrain V2 · 纯 Rust 极简本地记忆外挂"
)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// 只读汇总最近 N 天的本地使用日志
    Usage {
        #[arg(long, default_value_t = 30, value_parser = clap::value_parser!(u32).range(1..))]
        days: u32,
        #[arg(long)]
        json: bool,
    },
    /// 宿主 Hook 入口（读取 stdin JSON，输出宿主消费 JSON）
    Hook {
        #[arg(long)]
        host: String,
        #[arg(long)]
        event: String,
    },
    /// 记录长期规则的新增、修订或撤销，立即生效（规格见 docs/MEMORY_RULES.md）
    Flag {
        #[arg(long)]
        project: String,
        /// 本会话的宿主键，见 Tbrain 启动提示；找不到该会话时报错，不改用其他会话
        #[arg(long)]
        host_key: String,
        #[arg(long, value_parser = ["add", "supersede", "retire"])]
        op: String,
        /// 用户原话中表明这项要求的一段原文（逐字）
        #[arg(long)]
        quote: Option<String>,
        /// 依据所在的用户消息块，默认本会话最后一条用户消息
        #[arg(long, value_name = "U<n>", conflicts_with = "reuse_evidence")]
        block: Option<String>,
        /// 沿用目标规则原有的依据，用来纠正记错的标题、级别或范围
        #[arg(long)]
        reuse_evidence: bool,
        #[arg(long, value_parser = ["constraint", "principle", "decision"])]
        level: Option<String>,
        #[arg(long, value_parser = ["project", "worktree"])]
        scope: Option<String>,
        /// 短标题，仅用于导航
        #[arg(long)]
        title: Option<String>,
        #[arg(long, value_name = "R<n>")]
        target: Option<String>,
        /// 你看到的目标规则版本；与当前版本不符时拒绝修改
        #[arg(long)]
        base_version: Option<u32>,
        #[arg(long)]
        json: bool,
    },
    /// 从会话 Markdown 检查或重建待合并变更与审批结果
    Reindex {
        #[arg(long)]
        project: String,
        /// 只读比较（默认）
        #[arg(long, conflicts_with_all = ["write", "migrate"])]
        check: bool,
        /// 备份将覆盖的待办和索引文件后按 Markdown 写回，默认拒绝有损差异
        #[arg(long, conflicts_with = "migrate")]
        write: bool,
        /// 备份会话并从旧 pending.json 追加缺失字段，仅 Markdown 待合并的歧义项默认保留
        #[arg(long)]
        migrate: bool,
        /// 与 --migrate 同用，将确认已处理的歧义项补录为 MERGED，省略 ID 时处理全部歧义项
        #[arg(long, requires = "migrate", conflicts_with_all = ["write", "check"],
            num_args = 0..=1, value_delimiter = ',', value_name = "chg_id,...", action = clap::ArgAction::Set,
            value_parser = clap::builder::NonEmptyStringValueParser::new())]
        resolve_legacy: Option<Vec<String>>,
        /// 与 --write 同用，有损差异也按 Markdown 覆盖（会先备份）
        #[arg(long, requires = "write")]
        force: bool,
        #[arg(long)]
        json: bool,
    },
    /// [已冻结] 手动或定时触发统一 Dreaming 整理管线（默认单轮结构化提炼 + 遇未解 pending 按需升级工具循环；fast-batch 仅跑单轮提炼）
    #[command(hide = true)]
    Dream {
        #[arg(long)]
        project: Option<String>,
        #[arg(long)]
        force: bool,
        #[arg(long, default_value_t = 6, value_parser = clap::value_parser!(u32).range(1..))]
        batch_size: u32,
        #[arg(long, default_value_t = 0)]
        max_batches: usize,
        #[arg(long, default_value = "agent", value_parser = ["agent", "fast-batch"])]
        mode: String,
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
    /// 检查运行中的程序路径和 PATH 下的 tbrain 是否一致
    Doctor {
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
        #[arg(long, value_parser = clap::value_parser!(u64).range(1..))]
        timeout_secs: Option<u64>,
        #[arg(long)]
        test_llm: bool,
    },
    /// [已冻结] 同步或查询 Windows 夜间定时整理任务（冻结期间仅允许关闭）
    #[command(hide = true)]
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
    /// 按事件时间列出会话
    List {
        #[arg(long)]
        project: String,
        #[arg(long)]
        since: Option<String>,
        #[arg(long)]
        until: Option<String>,
        #[arg(long)]
        with_preview: bool,
        #[arg(long)]
        json: bool,
    },
    /// 搜索会话、事实、长期规则和待合并变更
    Search {
        #[arg(long)]
        project: String,
        #[arg(long)]
        query: String,
        #[arg(long, default_value = "any", value_parser = ["any", "all"])]
        mode: String,
        #[arg(long, default_value = "all", value_parser = ["all", "user", "assistant"])]
        role: String,
        #[arg(long, default_value = "auto", value_parser = ["auto", "raw", "pruned"])]
        view: String,
        #[arg(long)]
        since: Option<String>,
        #[arg(long)]
        until: Option<String>,
        #[arg(long, default_value_t = 12)]
        limit: usize,
        #[arg(long, default_value = "relevance", value_parser = ["relevance", "session"])]
        group_by: String,
        #[arg(long, default_value_t = 1)]
        page: usize,
        #[arg(long, default_value_t = 3)]
        max_windows: usize,
        #[arg(long, default_value_t = 1200)]
        snippet_chars: usize,
        #[arg(long)]
        no_facts: bool,
        #[arg(long)]
        json: bool,
    },
    /// 读取索引或会话。--stdin-json 接收 JSON 请求数组
    Read {
        #[arg(long)]
        project: String,
        #[arg(long, required_unless_present = "stdin_json")]
        target: Vec<String>,
        #[arg(long, conflicts_with = "target")]
        stdin_json: bool,
        #[arg(long, default_value = "all", value_parser = ["all", "user", "assistant"])]
        role: String,
        #[arg(long, default_value = "auto", value_parser = ["auto", "raw", "pruned"])]
        view: String,
        #[arg(long, default_value_t = 1)]
        start: usize,
        #[arg(long, default_value_t = 200)]
        limit: usize,
        #[arg(long)]
        around_line: Option<usize>,
        #[arg(long)]
        around_block: Option<String>,
        #[arg(long, default_value_t = 14000)]
        max_chars: usize,
        #[arg(long, default_value_t = 0)]
        start_char: usize,
        #[arg(long)]
        json: bool,
    },
    /// 按时间线导出全部经 #U# 出处校验的用户原子事实与长期规则
    Facts {
        #[arg(long)]
        project: String,
        #[arg(long)]
        since: Option<String>,
        #[arg(long)]
        until: Option<String>,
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
        #[arg(long, value_name = "ID", conflicts_with = "reject")]
        approve: Option<String>,
        #[arg(long, value_name = "ID")]
        reject: Option<String>,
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

fn project_store(cfg: &TbrainConfig, project: &str) -> Result<ProjectStore> {
    let proj = cfg
        .projects
        .iter()
        .find(|p| p.id == project || p.name.eq_ignore_ascii_case(project))
        .ok_or_else(|| anyhow::anyhow!("未找到项目: {project}"))?;
    Ok(ProjectStore::new(&cfg.memory_root, &proj.id, &proj.name))
}

fn with_usage(
    command: &'static str,
    project: &str,
    execute: impl FnOnce(&TbrainConfig, &mut Usage, &mut String) -> Result<()>,
) -> Result<()> {
    let mut usage = Usage::start(command);
    let cfg = load_config()?;
    usage.project = cfg.projects
        .iter()
        .find(|p| p.id == project || p.name.eq_ignore_ascii_case(project))
        .map(|p| p.id.clone());
    let mut output = String::new();
    let result = execute(&cfg, &mut usage, &mut output);
    print!("{output}");
    if usage.enabled() {
        usage.out_chars = output.chars().count();
        let (role, caller) = role_and_caller(None, &Value::Null, &cfg.role_policy);
        usage.finish(&role, caller, result.as_ref().err());
    }
    result
}

fn run() -> Result<()> {
    let cli = Cli::parse();
    match cli.command {
        Commands::Usage { days, json } => {
            let summary = summarize(days)?;
            if json {
                println!("{}", serde_json::to_string_pretty(&summary)?);
            } else {
                print!("{summary}");
            }
        }
        Commands::Hook { host, event } => {
            let mut input = String::new();
            let _ = io::stdin().read_to_string(&mut input);
            let payload: Value = serde_json::from_str(input.trim())
                .unwrap_or_else(|_| Value::Object(Default::default()));
            let cfg = load_config().unwrap_or_default();
            let out = handle_hook(&cfg, &host, &event, &payload)
                .unwrap_or_else(|_| serde_json::json!({}));
            println!("{}", serde_json::to_string(&out)?);
        }
        Commands::Reindex { project, write, migrate, resolve_legacy, force, json, .. } => {
            use tbrain_core::reindex::{reindex_with_resolution, Mode};
            let store = project_store(&load_config()?, &project)?;
            let mode = if write { Mode::Write } else if migrate { Mode::Migrate } else { Mode::Check };
            let report = reindex_with_resolution(&store, mode, force, resolve_legacy.as_deref())?;
            if json {
                println!("{}", serde_json::to_string_pretty(&report)?);
            } else {
                let result = match mode {
                    Mode::Check => "只读检查",
                    Mode::Write => "已写回，以下为写前差异",
                    Mode::Migrate => "已迁移，以下为剩余差异",
                };
                println!("{result}。待合并 {} 条，审批与退役 {} 条，补充 {} 条，差异 {} 项",
                    report.pending_count, report.decisions.len(), report.migrated, report.differences.len());
                for (label, diffs) in [
                    ("有损差异", report.lossy_differences.as_slice()),
                    ("增补差异", report.additive_differences.as_slice()),
                    ("其他差异", report.other_differences()),
                ] {
                    if !diffs.is_empty() {
                        println!("{label}（{} 项）", diffs.len());
                        for diff in diffs {
                            println!("- {diff}");
                        }
                    }
                }
                for backup in report.backups {
                    println!("备份 {backup}");
                }
            }
        }
        Commands::Flag {
            project,
            host_key,
            op,
            quote,
            block,
            reuse_evidence,
            level,
            scope,
            title,
            target,
            base_version,
            json,
        } => with_usage("flag", &project, |cfg, usage, output| {
            let request = RuleRequest {
                project_id: project.clone(),
                host_key,
                op: match op.as_str() {
                    "add" => RuleOp::Add,
                    "supersede" => RuleOp::Supersede,
                    _ => RuleOp::Retire,
                },
                quote,
                block,
                reuse_evidence,
                level: level.map(|level| match level.as_str() {
                    "constraint" => RuleLevel::Constraint,
                    "decision" => RuleLevel::Decision,
                    _ => RuleLevel::Principle,
                }),
                scope: scope.map(|scope| match scope.as_str() {
                    "worktree" => RuleScope::Worktree,
                    _ => RuleScope::Project,
                }),
                title,
                target,
                base_version,
            };
            let outcome = apply_rule_request(cfg, &request)?;
            usage.set_counts(1, 1);
            if json {
                writeln!(output, "{}", serde_json::to_string_pretty(&outcome)?)?;
            } else {
                let r = &outcome.rule;
                let scope = r.worktree.as_deref().map_or("全项目".into(), |w| format!("仅工作树 {w}"));
                let line = match outcome.action {
                    "add" => format!("已新增 {} v{}（{} · {scope}）：{}", r.id, r.version, r.level.label(), r.text),
                    "supersede" => format!("已修订 {} → v{}（{} · {scope}）：{}", r.id, r.version, r.level.label(), r.text),
                    "retire" => format!("已撤销 {} v{}：{}", r.id, r.version, r.text),
                    _ => format!("已有相同规则 {} v{}，未重复记录：{}", r.id, r.version, r.text),
                };
                writeln!(output, "{line}\n依据 {}", r.source_ref)?;
            }
            Ok(())
        })?,
        Commands::Dream {
            project,
            force,
            batch_size,
            max_batches,
            mode,
            json,
        } => {
            ensure_dreaming_enabled()?;
            let cfg = load_config()?;
            let opts = DreamOptions {
                project_id: project,
                force,
                batch_size: batch_size as usize,
                max_batches,
                mode: if mode == "fast-batch" {
                    DreamMode::FastBatch
                } else {
                    DreamMode::Agent
                },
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
                    let mark = match (h.connected, h.status.as_str()) {
                        (true, "stale") => "[需修复]",
                        (true, "needs_trust") => "[待信任]",
                        (true, _) => "[已接通]",
                        (false, _) => "[已断开]",
                    };
                    println!("  {} {} - {}", mark, h.display_name, h.detail);
                }
            }
        }
        Commands::Doctor { json } => doctor::doctor(json)?,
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
            timeout_secs,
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
            if let Some(seconds) = timeout_secs {
                cfg.llm.timeout_secs = seconds;
                changed = true;
            }
            if changed {
                let path = config_path();
                if path.exists() {
                    std::fs::copy(&path, path.with_extension("json.bak"))?;
                }
                save_config(&cfg)?;
            }
            if test_llm {
                let msg = test_llm_connection(&cfg.llm)?;
                println!("{}", serde_json::json!({ "ok": true, "message": msg }));
            } else {
                cfg.llm.api_key.clear();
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
            if cfg.dream_schedule.enabled {
                // 冻结期间只允许关闭定时任务
                ensure_dreaming_enabled()?;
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
                        "retired_rules": meta.retired_rules,
                        "pending": pending,
                        "sessions": meta.sessions
                    }))?
                );
            } else {
                println!("{}", std::fs::read_to_string(store.index_path())?);
            }
        }
        Commands::List {
            project,
            since,
            until,
            with_preview,
            json,
        } => with_usage("list", &project, |cfg, usage, output| {
            let result = list_sessions(
                &project_store(cfg, &project)?,
                &ListRequest {
                    since,
                    until,
                    with_preview,
                },
            )?;
            usage.set_counts(result.sessions.len(), result.sessions.len());
            if json {
                writeln!(output, "{}", serde_json::to_string_pretty(&result)?)?;
            } else {
                for session in result.sessions {
                    writeln!(
                        output,
                        "{}  {}  {} ({})",
                        session.date, session.session_id, session.title, session.total_blocks
                    )?;
                    if let Some(preview) = session.user_preview {
                        writeln!(output, "  [USER] {preview}")?;
                    }
                }
            }
            Ok(())
        })?,
        Commands::Search {
            project,
            query,
            mode,
            role,
            view,
            since,
            until,
            limit,
            group_by,
            page,
            max_windows,
            snippet_chars,
            no_facts,
            json,
        } => with_usage("search", &project, |cfg, usage, output| {
            let result = search_memory(
                &project_store(cfg, &project)?,
                &SearchRequest {
                    query,
                    mode,
                    role,
                    view,
                    since,
                    until,
                    limit,
                    max_windows,
                    snippet_chars,
                    include_facts: !no_facts,
                    group_by,
                    page,
                },
            )?;
            usage.set_counts(
                result.hits.len() + result.partial_hits.len(),
                result.total_matching_sessions,
            );
            if json {
                writeln!(output, "{}", serde_json::to_string_pretty(&result)?)?;
            } else {
                writeln!(output, "{}", result.coverage_summary)?;
                for hit in result.hits {
                    writeln!(output, "\n{}  {}  {}", hit.date, hit.title, hit.path)?;
                    for window in hit.windows {
                        writeln!(
                            output,
                            "{} {}  {}",
                            window.speaker_tag, window.block_id, window.excerpt
                        )?;
                    }
                }
                for fact in result.matched_facts {
                    let quote = fact
                        .quote
                        .as_deref()
                        .map(|quote| format!(" | “{quote}”"))
                        .unwrap_or_default();
                    writeln!(
                        output,
                        "[{}] {} ({}{quote})",
                        fact.basis, fact.text, fact.source_ref
                    )?;
                }
                for rule in result.matched_rules {
                    writeln!(output, "[长期规则] {} ({})", rule.text, rule.source_ref)?;
                }
                for pending in result.matched_pending {
                    let label = pending.superseded_by.map_or_else(
                        || "[待合并]".into(),
                        |id| format!("[待合并 · 已被 {id} 取代，勿用]"),
                    );
                    writeln!(
                        output,
                        "{label} {} {}",
                        pending.source,
                        pending.change.note.as_deref().unwrap_or("")
                    )?;
                }
                if !result.unexpanded_sessions.is_empty() {
                    writeln!(output, "\n后续页会话")?;
                    for session in result.unexpanded_sessions {
                        let line: String =
                            format!("{} {} {}", session.date, session.session_id, session.title)
                                .chars()
                                .take(60)
                                .collect();
                        writeln!(output, "{line}")?;
                    }
                }
            }
            Ok(())
        })?,
        Commands::Read {
            project,
            target,
            stdin_json,
            role,
            view,
            start,
            limit,
            around_line,
            around_block,
            max_chars,
            start_char,
            json,
        } => with_usage("read", &project, |cfg, usage, output| {
            let requests: Vec<ReadRequest> = if stdin_json {
                let mut input = String::new();
                io::stdin().read_to_string(&mut input)?;
                serde_json::from_str(input.trim_start_matches('\u{feff}'))?
            } else {
                target
                    .into_iter()
                    .map(|target| ReadRequest {
                        target,
                        role: role.clone(),
                        view: view.clone(),
                        start,
                        limit,
                        around_line,
                        around_block: around_block.clone(),
                        max_chars,
                        start_char,
                    })
                    .collect()
            };
            let results = read_memory_batch(&project_store(cfg, &project)?, &requests);
            let successes = results
                .iter()
                .filter(|item| matches!(item, ReadBatchItem::Success(_)))
                .count();
            usage.set_counts(successes, results.len());
            let failures = results.len() - successes;
            if failures > 0 {
                usage.error_kind = results.iter().find_map(|item| match item {
                    ReadBatchItem::Error { error, .. } => Some(message_kind(error)),
                    _ => None,
                });
            }
            if json || stdin_json {
                if !stdin_json && results.len() == 1 {
                    writeln!(output, "{}", serde_json::to_string_pretty(&results[0])?)?;
                } else {
                    writeln!(output, "{}", serde_json::to_string_pretty(&results)?)?;
                }
            } else {
                for result in results {
                    let result = match result {
                        ReadBatchItem::Success(result) => result,
                        ReadBatchItem::Error { target, error } => {
                            writeln!(output, "{target}: {error}")?;
                            continue;
                        }
                    };
                    writeln!(
                        output,
                        "{} [{}] ({}–{}/{})",
                        result.resolved_path,
                        result.view_used,
                        result.start,
                        result.end,
                        result.total_lines
                    )?;
                    writeln!(output, "{}", result.content)?;
                    if let Some(line) = result.next_start {
                        writeln!(
                            output,
                            "下一页 --start {line} --start-char {}",
                            result.next_start_char.unwrap_or(0)
                        )?;
                    }
                }
            }
            if failures > 0 && successes == 0 {
                anyhow::bail!("所有读取项均失败（{failures} 项）");
            }
            Ok(())
        })?,
        Commands::Facts {
            project,
            since,
            until,
            json,
        } => with_usage("facts", &project, |cfg, usage, output| {
            let result = list_facts(
                &project_store(cfg, &project)?,
                &FactsRequest { since, until },
            )?;
            usage.set_counts(result.facts.len(), result.total_facts);
            if json {
                writeln!(output, "{}", serde_json::to_string_pretty(&result)?)?;
            } else {
                writeln!(
                    output,
                    "共 {} 条已校验事实（覆盖 {} 场会话），{} 条活跃长期规则",
                    result.total_facts,
                    result.total_sessions_with_facts,
                    result.rules.len()
                )?;
                for f in result.facts {
                    let d = f.event_date.as_deref().unwrap_or(&f.session_date);
                    writeln!(
                        output,
                        "- [{} | rec:{}] {} ({})",
                        d, f.session_date, f.text, f.source_ref
                    )?;
                }
            }
            Ok(())
        })?,
        Commands::Rules {
            project,
            cwd,
            json,
            approve,
            reject,
        } => with_usage("rules", &project, |cfg, usage, output| {
            let cwd_path = cwd.as_deref().map(std::path::Path::new);
            if let Some(id) = approve.as_deref().or(reject.as_deref()) {
                review_candidate_rule(cfg, &project, cwd_path, id, approve.is_some())?;
            }
            let report = resolve_effective_rules(cfg, &project, cwd_path)?;
            usage.set_counts(report.effective_rules.len(), report.effective_rules.len());
            if json {
                writeln!(output, "{}", serde_json::to_string_pretty(&report)?)?;
            } else {
                output.push_str(&render_rules_text(&report));
            }
            Ok(())
        })?,
        Commands::Verify { project, cwd, json } => {
            let mut passed = false;
            with_usage("verify", &project, |cfg, usage, output| {
                let cwd_path = cwd.as_deref().map(std::path::Path::new);
                let artifact = run_verify(cfg, &project, cwd_path)?;
                let total = artifact.checks.len() + artifact.fitness.len();
                usage.set_counts(total, total);
                passed = artifact.passed;
                if !passed {
                    usage.error_kind = Some("verification_failed");
                }
                if json {
                    writeln!(output, "{}", serde_json::to_string_pretty(&artifact)?)?;
                } else {
                    writeln!(
                        output,
                        "{}",
                        std::fs::read_to_string(&artifact.artifact_path)?
                    )?;
                }
                Ok(())
            })?;
            if !passed {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flag_parses_a_supersede_and_rejects_unknown_ops_or_mixed_evidence() {
        let cli = Cli::try_parse_from([
            "tbrain", "flag", "--project", "demo", "--host-key", "codex:s1", "--op", "supersede",
            "--target", "R3", "--base-version", "2", "--quote", "以后都用 pwsh", "--title", "脚本用 pwsh",
        ])
        .unwrap();
        let Commands::Flag { op, target, base_version, quote, .. } = cli.command else {
            panic!("expected flag command");
        };
        assert_eq!((op.as_str(), target.as_deref(), base_version), ("supersede", Some("R3"), Some(2)));
        assert_eq!(quote.as_deref(), Some("以后都用 pwsh"));
        let base = ["tbrain", "flag", "--project", "demo", "--host-key", "codex:s1"];
        assert!(Cli::try_parse_from(["tbrain", "flag", "--project", "demo", "--op", "add"]).is_err());
        assert!(Cli::try_parse_from([&base[..], &["--op", "new"]].concat()).is_err());
        assert!(Cli::try_parse_from(
            [&base[..], &["--op", "retire", "--block", "U2", "--reuse-evidence"]].concat()
        )
        .is_err());
    }
}
