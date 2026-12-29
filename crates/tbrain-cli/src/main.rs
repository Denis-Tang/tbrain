mod doctor;

use anyhow::Result;
use clap::{Parser, Subcommand};
use serde_json::Value;
use std::fmt::Write as _;
use std::io::{self, Read};
use std::path::PathBuf;
use tbrain_core::config::{config_path, load_config, save_config, ProjectConfig, TbrainConfig};
use tbrain_core::hook::handle_hook;
use tbrain_core::hosts::{connect_host, disconnect_host, status_all, ALL_HOSTS};
use tbrain_core::role::role_and_caller;
use tbrain_core::rules::{render_rules_text, resolve_memory_rules};
use tbrain_core::ruleops::{apply_rule_request, RuleOp, RuleRequest, RuleScope};
use tbrain_core::read::{list_sessions, read_memory_batch, ListRequest, ReadBatchItem, ReadRequest};
use tbrain_core::search::{render_text, search_memory, SearchRequest};
use tbrain_core::storage::{ProjectStore, RuleLevel};
use tbrain_core::usage::{message_kind, summarize, Usage};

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
    /// 旧命令，已移除：只为不挡住旧版 Git 钩子（verify || exit 1）里的提交
    #[command(hide = true)]
    Verify {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        _args: Vec<String>,
    },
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
        #[arg(long, value_parser = ["add", "supersede", "retire", "repeat"])]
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
    /// 从会话 Markdown 检查或恢复会话目录和规则索引
    Reindex {
        #[arg(long)]
        project: String,
        /// 只读比较（默认）
        #[arg(long, conflicts_with = "write")]
        check: bool,
        /// 先备份，再补齐缺失的会话并按决定记录恢复规则
        #[arg(long)]
        write: bool,
        #[arg(long)]
        json: bool,
    },
    /// 接通指定宿主（antigravity / codex / claude / pi / dsh / all）
    Connect { host: String },
    /// 清爽断开指定宿主（仅移除 Tbrain 块，零残留）
    Disconnect { host: String },
    /// 查看各宿主接入状态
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
    /// 查看或修改记忆根目录
    Config {
        #[arg(long)]
        memory_root: Option<String>,
    },
    /// 查看某项目的长期规则、退役规则与会话目录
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
    /// 搜索会话原话与长期规则（命中的原话会标出对应规则是否现行）
    Search {
        #[arg(long)]
        project: String,
        #[arg(long)]
        query: String,
        #[arg(long, default_value = "any", value_parser = ["any", "all"])]
        mode: String,
        #[arg(long, default_value = "all", value_parser = ["all", "user", "assistant"])]
        role: String,
        /// 旧参数，已无作用：只有一份原话。保留它是为了不让旧提示里的命令报错
        #[arg(long, hide = true)]
        view: Option<String>,
        #[arg(long)]
        since: Option<String>,
        #[arg(long)]
        until: Option<String>,
        #[arg(long, default_value_t = 12)]
        limit: usize,
        /// 旧参数：session 等于 --max-windows 1
        #[arg(long, hide = true, value_parser = ["relevance", "session"])]
        group_by: Option<String>,
        #[arg(long, default_value_t = 1)]
        page: usize,
        /// 一场会话在一页里最多放几条消息
        #[arg(long, default_value_t = 20)]
        max_windows: usize,
        #[arg(long, default_value_t = 1200)]
        snippet_chars: usize,
        /// auto：查询里的时间说法（“上周”“two weeks ago”）让那段时间的会话排在前面；off：只按关键词
        #[arg(long, default_value = "auto", value_parser = ["auto", "off"])]
        time: String,
        /// off（默认，纯非向量）；auto：查询的词在记忆里搜不到时，才按 R1 门控调用本地向量模型按意思找几条（需 `tbrain vector install`）
        #[arg(long, default_value = "off", value_parser = ["auto", "off"])]
        vector: String,
        /// 显式指定当前工作树根路径（默认从当前目录自动识别），用于正式工作树作用域隔离
        #[arg(long)]
        worktree: Option<String>,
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
        /// 旧参数，已无作用：只有一份原话。保留它是为了不让旧提示里的命令报错
        #[arg(long, hide = true)]
        view: Option<String>,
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
    /// 列出现行长期规则及其原话
    Rules {
        #[arg(long)]
        project: String,
        #[arg(long)]
        json: bool,
    },
    /// 可选的本地向量兜底：install 下载模型，status 查看状态，warm 预先计算已有记忆的向量
    Vector {
        #[command(subcommand)]
        action: VectorAction,
    },
    /// 把时间说法换算成日期区间（“上周三”“two weeks ago”），输出 JSON
    Dates {
        #[arg(long, required_unless_present = "stdin_jsonl")]
        text: Option<String>,
        /// 基准日期 YYYY-MM-DD，默认本地今天（TBRAIN_NOW / TBRAIN_TZ 可固定）；批量时用于没写 anchor 的行
        #[arg(long)]
        anchor: Option<String>,
        /// 每行一个 {"text": "...", "anchor": "YYYY-MM-DD"}，逐行输出结果
        #[arg(long, conflicts_with = "text")]
        stdin_jsonl: bool,
    },
}

#[derive(Subcommand)]
enum VectorAction {
    /// 下载固定版本的多语言小模型（约 250 MB）并逐个校验 SHA-256
    Install,
    /// 组件、模型与各项目向量缓存的状态
    Status,
    /// 为项目（默认全部）预先计算向量
    Warm {
        #[arg(long)]
        project: Option<String>,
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
        .find_project(project)
        .ok_or_else(|| anyhow::anyhow!("未找到项目: {project}"))?;
    Ok(ProjectStore::new(&cfg.memory_root, &proj.id, &proj.name))
}

fn projects_to_warm<'a>(cfg: &'a TbrainConfig, project: Option<&str>) -> Result<&'a [ProjectConfig]> {
    match project {
        Some(project) => cfg
            .find_project(project)
            .map(std::slice::from_ref)
            .ok_or_else(|| anyhow::anyhow!("未找到项目: {project}")),
        None => Ok(&cfg.projects),
    }
}

fn with_usage(
    command: &'static str,
    project: &str,
    execute: impl FnOnce(&TbrainConfig, &mut Usage, &mut String) -> Result<()>,
) -> Result<()> {
    let mut usage = Usage::start(command);
    let cfg = load_config()?;
    usage.project = cfg.find_project(project).map(|p| p.id.clone());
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
        Commands::Verify { .. } => eprintln!("`tbrain verify` 已移除；这个 Git 钩子可以删掉"),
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
        Commands::Reindex { project, write, json, .. } => {
            use tbrain_core::reindex::{reindex, Mode};
            let store = project_store(&load_config()?, &project)?;
            let mode = if write { Mode::Write } else { Mode::Check };
            let report = reindex(&store, mode)?;
            if json {
                println!("{}", serde_json::to_string_pretty(&report)?);
            } else {
                let result = match mode {
                    Mode::Check => "只读检查",
                    Mode::Write => "写回模式，以下为写前差异",
                };
                println!("{result}。决定记录 {} 条，差异 {} 项", report.decisions.len(), report.differences.len());
                for diff in &report.differences {
                    println!("- {diff}");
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
                    "repeat" => RuleOp::Repeat,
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
                cwd: std::env::current_dir().ok(),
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
                    "repeat" => format!("已记录：{} v{} {}{}", r.id, r.version, r.text, r.repeat_note()),
                    _ => format!("这句话已经记录在 {} v{}，未重复记录：{}", r.id, r.version, r.text),
                };
                let source = r.repeats.last().filter(|_| outcome.action == "repeat").map_or(&r.source_ref, |again| &again.source_ref);
                writeln!(output, "{line}\n依据 {source}")?;
            }
            Ok(())
        })?,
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
            let cfg = load_config()?;
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "version": tbrain_core::VERSION,
                        "memory_root": cfg.memory_root,
                        "projects": cfg.projects.len(),
                        "hosts": hosts
                    }))?
                );
            } else {
                println!("Tbrain V2 ({})", tbrain_core::VERSION);
                println!("记忆根目录: {}", cfg.memory_root.display());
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
                    let _guard = store.lock()?;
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
        Commands::Config { memory_root } => {
            let mut cfg = load_config()?;
            let mut changed = false;
            if let Some(m) = memory_root {
                cfg.memory_root = PathBuf::from(m);
                changed = true;
            }
            if changed {
                let path = config_path();
                if path.exists() {
                    std::fs::copy(&path, path.with_extension("json.bak"))?;
                }
                save_config(&cfg)?;
            }
            println!("{}", serde_json::to_string_pretty(&cfg)?);
        }
        Commands::Inspect { project, json } => {
            let cfg = load_config()?;
            let proj = cfg
                .find_project(&project)
                .ok_or_else(|| anyhow::anyhow!("未找到项目: {}", project))?;
            let store = ProjectStore::new(&cfg.memory_root, &proj.id, &proj.name);
            let meta = store.load_index_meta()?;
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "project": proj,
                        "index_path": store.index_path(),
                        "rules": meta.rules,
                        "retired_rules": meta.retired_rules,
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
            view: _,
            since,
            until,
            limit,
            group_by,
            page,
            max_windows,
            snippet_chars,
            time,
            vector,
            worktree,
            json,
        } => with_usage("search", &project, |cfg, usage, output| {
            let store = project_store(cfg, &project)?;
            let worktree = match worktree {
                Some(explicit) => {
                    let trimmed = explicit.trim();
                    (!trimmed.is_empty()).then(|| trimmed.to_string())
                }
                None => std::env::current_dir().ok().and_then(|cwd| {
                    let cwd_str = cwd.to_string_lossy();
                    let belongs = cfg
                        .resolve_project_for_cwd(&cwd_str)
                        .is_some_and(|p| p.id == store.project_id);
                    belongs
                        .then(|| tbrain_core::gitinfo::worktree_of(&cwd))
                        .flatten()
                        .map(|w| tbrain_core::gitinfo::display_path(&w.top))
                }),
            };
            let result = search_memory(
                &store,
                &SearchRequest {
                    query,
                    mode,
                    role,
                    since,
                    until,
                    limit,
                    max_windows: if group_by.as_deref() == Some("session") { 1 } else { max_windows },
                    snippet_chars,
                    page,
                    time,
                    clock: None,
                    vector,
                    embedder: None,
                    worktree,
                },
            )?;
            usage.set_counts(
                result.hits.len() + result.partial_hits.len(),
                result.total_matching_sessions,
            );
            if json {
                writeln!(output, "{}", serde_json::to_string(&result)?)?;
            } else {
                write!(output, "{}", render_text(&result))?;
            }
            Ok(())
        })?,
        Commands::Read {
            project,
            target,
            stdin_json,
            role,
            view: _,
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
                        "{} ({}–{}/{})",
                        result.resolved_path,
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
        Commands::Rules { project, json } => with_usage("rules", &project, |cfg, usage, output| {
            let memory = resolve_memory_rules(cfg, &project)?;
            usage.set_counts(memory.rules.len(), memory.rules.len());
            if json {
                let mut report = serde_json::json!({
                    "project_id": memory.project.id, "project_name": memory.project.name, "rules": memory.rules,
                });
                if !memory.damage.is_empty() {
                    report["damage"] = Value::String(memory.damage);
                }
                writeln!(output, "{}", serde_json::to_string_pretty(&report)?)?;
            } else {
                output.push_str(&render_rules_text(cfg, &memory));
            }
            Ok(())
        })?,
        Commands::Vector { action } => {
            use tbrain_core::vector;
            match action {
                VectorAction::Install => {
                    let dir = vector::model_dir();
                    vector::install_model(&dir, |line| eprintln!("{line}"))?;
                    println!("{}", serde_json::json!({ "ok": true, "model": vector::MODEL_NAME, "dir": dir,
                        "helper": vector::helper_exe() }));
                }
                VectorAction::Status => {
                    let cfg = load_config()?;
                    let dir = vector::model_dir();
                    let caches: Vec<Value> = cfg.projects.iter().map(|p| {
                        let path = vector::VectorCache::path_for(&p.id, vector::MODEL_NAME);
                        serde_json::json!({ "project": p.id, "vectors": vector::VectorCache::load_for_model(path.clone(), vector::MODEL_NAME).len(), "path": path })
                    }).collect();
                    println!("{}", serde_json::to_string_pretty(&serde_json::json!({
                        "helper": vector::helper_exe(),
                        "model": vector::MODEL_NAME,
                        "model_dir": dir,
                        "missing_files": vector::missing_model_files(&dir),
                        "ready": vector::system_embedder().is_ok(),
                        "caches": caches,
                    }))?);
                }
                VectorAction::Warm { project } => {
                    let cfg = load_config()?;
                    let projects = projects_to_warm(&cfg, project.as_deref())?;
                    let embedder = vector::system_embedder().map_err(|why| anyhow::anyhow!(why))?;
                    for p in projects {
                        let started = std::time::Instant::now();
                        let store = ProjectStore::new(&cfg.memory_root, &p.id, &p.name);
                        let (messages, added) = tbrain_core::search::warm_vectors(&store, &embedder)?;
                        println!("{}", serde_json::json!({ "project": p.id, "messages": messages, "embedded": added,
                            "seconds": started.elapsed().as_secs_f32() }));
                    }
                }
            }
        }
        Commands::Dates { text, anchor, stdin_jsonl } => {
            use tbrain_core::temporal;
            let today = temporal::local_date(temporal::now(), temporal::zone());
            let resolve = |text: &str, anchor: Option<&str>| -> Result<Value> {
                let anchor = match anchor {
                    Some(raw) => chrono::NaiveDate::parse_from_str(raw.trim(), "%Y-%m-%d")
                        .map_err(|_| anyhow::anyhow!("anchor 须为 YYYY-MM-DD：{raw}"))?,
                    None => today,
                };
                Ok(serde_json::json!({ "anchor": anchor, "mentions": temporal::mentions(text, anchor) }))
            };
            if stdin_jsonl {
                let mut input = String::new();
                io::stdin().read_to_string(&mut input)?;
                for line in input.lines().filter(|l| !l.trim().is_empty()) {
                    let row: Value = serde_json::from_str(line)?;
                    let text = row["text"].as_str().unwrap_or_default();
                    println!("{}", resolve(text, row["anchor"].as_str().or(anchor.as_deref()))?);
                }
            } else {
                println!("{}", resolve(text.as_deref().unwrap_or_default(), anchor.as_deref())?);
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vector_warm_selects_the_project_by_id_or_display_name() {
        let mut cfg = TbrainConfig::default();
        cfg.upsert_project("First Project".into(), vec![]);
        cfg.upsert_project("Other Project".into(), vec![]);

        for name in ["first-project", "FIRST PROJECT"] {
            let selected = projects_to_warm(&cfg, Some(name)).unwrap();
            assert_eq!(selected.len(), 1);
            assert_eq!(selected[0].id, "first-project");
        }
        assert_eq!(projects_to_warm(&cfg, None).unwrap().len(), 2);
        assert!(projects_to_warm(&cfg, Some("FIRST-PROJECT")).is_err());
    }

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
