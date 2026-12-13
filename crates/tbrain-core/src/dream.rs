use crate::config::{LlmConfig, ProjectConfig, TbrainConfig};
use crate::flag::{pending_statuses, FlagStatus};
use crate::rules::{
    load_hardening_suggestions, save_hardening_suggestions, HardeningSuggestion, RuleAction,
};
use crate::storage::{
    collapse_whitespace, is_pasted_content, normalize_topic, parse_source_ref_blocks,
    read_and_parse_session, source_ref_basis, verify_extractive_anchor,
    verify_extractive_anchor_with_year, CandidateRule, ChangeKind, LongTermRule, MessageBlock,
    PendingChange, ProjectStore, PruneRange, SessionFact, SessionIndexEntry,
};
use anyhow::{anyhow, bail, Context, Result};
use chrono::{DateTime, Duration, Local, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

#[cfg(test)]
mod tests;

/// Dreaming 暂时冻结：V2.4 评测（LoCoMo 离线检索 +0.43%、100 题配对 82→79、
/// 工程 21 探针持平）未证明净收益，且单轮全量约耗 254 万 tokens。
/// 代码与测试保留以便后续打磨；CLI 与桌面端入口在冻结时拒绝运行。
/// 解冻：改为 `false`，或临时设置环境变量 `TBRAIN_ENABLE_DREAMING=1` 做实验。
pub const DREAMING_FROZEN: bool = true;
pub const ENABLE_DREAMING_ENV: &str = "TBRAIN_ENABLE_DREAMING";

pub fn dreaming_enabled() -> bool {
    !DREAMING_FROZEN
        || std::env::var(ENABLE_DREAMING_ENV)
            .map(|v| v.trim() == "1")
            .unwrap_or(false)
}

pub fn ensure_dreaming_enabled() -> Result<()> {
    if dreaming_enabled() {
        Ok(())
    } else {
        bail!(
            "Dreaming 已冻结（V2.4 评测未证明净收益，待后续打磨）。\
             flag 仍可登记待合并变更及其取代关系。\
             如需临时实验，请设置环境变量 {}=1",
            ENABLE_DREAMING_ENV
        )
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DreamProgressEvent {
    pub stage: String,
    pub percent: u8,
    pub project_id: String,
    pub project_name: String,
    pub message: String,
    pub done: bool,
    #[serde(default)]
    pub error: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DreamProjectReport {
    pub project_id: String,
    pub project_name: String,
    pub sessions_processed: usize,
    pub pruned_blocks: usize,
    pub rules_count: usize,
    pub pending_cleared: usize,
    pub skipped_active: usize,
    pub summary: String,
    #[serde(default)]
    pub batches_run: usize,
    #[serde(default)]
    pub rules_rejected: usize,
    #[serde(default)]
    pub facts_indexed: usize,
    #[serde(default)]
    pub retired_rules_count: usize,
    #[serde(default)]
    pub skipped_filtered: usize,
    #[serde(default)]
    pub prompt_tokens: u64,
    #[serde(default)]
    pub completion_tokens: u64,
    #[serde(default)]
    pub total_tokens: u64,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum DreamMode {
    #[default]
    Agent,
    FastBatch,
}

#[derive(Debug, Clone)]
pub struct DreamOptions {
    pub project_id: Option<String>,
    pub force: bool,
    pub cancel: Arc<AtomicBool>,
    pub batch_size: usize,
    pub max_batches: usize,
    pub mode: DreamMode,
}

impl Default for DreamOptions {
    fn default() -> Self {
        Self {
            project_id: None,
            force: false,
            cancel: Arc::new(AtomicBool::new(false)),
            batch_size: 6,
            max_batches: 0,
            mode: DreamMode::Agent,
        }
    }
}

const TINY_AGENT_SYSTEM_PROMPT: &str = r#"你是 Tbrain 内置的极简记忆整理代理（Dreaming Agent）。你只能使用给定的 5 个工具，严禁擅自发挥，且绝不触碰用户的 Git 工作区。

严格遵守以下铁律：
1. **只删不改**：你永远不能改写任何会话原话。精简会话时，只能调用 `apply_prune` 提交要删除的冗余区间（重复啰嗦、大段报错、无效来回试错），程序会在独立的精简阅读版上物理删除并自动插入接续标记。凡是带有规则出处或变更标记的受保护块，绝不删除。绝不删除含具体事实、数字、实体、推荐清单或决策结论的块。
2. 用 `update_rules_and_index` 修正本批提取遗留的问题。每条规则和事实都必须提供原话 `quote`（最多 80 字）和 `source_ref`。用户原话用 `sessions/...md#U3`。只有用户明确确认的助手提议才可用 `sessions/...md#A2+U3`；单独引用助手块无效。
3. **推动文字规则升级为硬门禁**：若发现某条长期规则反复出现或具备明确可观察的失败条件，可调用 `suggest_hardening` 在本机记录一条待加固建议（供白天开发 Agent 走正常 Git 流程补进 `.tbrain/contract.toml`）。
4. **变更仲裁**：待合并列表已排除被取代的变更。各项分别处理。撤回项只用于撤回，有目标规则时提交退役。
5. **写入顺序**：先更新规则和事实以登记用户原话出处，再提交剪辑，最后调用 `clear_pending` 清空已确认处理的变更 ID。完成后输出一句简短中文总结即可。"#;

pub fn test_llm_connection(llm: &LlmConfig) -> Result<String> {
    if llm.base_url.trim().is_empty() || llm.model.trim().is_empty() {
        return Err(anyhow!("请先配置模型地址（base_url）和模型名称（model）"));
    }
    let url = format!("{}/chat/completions", llm.base_url.trim_end_matches('/'));
    let client = reqwest::blocking::Client::builder()
        .timeout(std::time::Duration::from_secs(llm.timeout_secs.min(30)))
        .build()?;
    let mut req = client.post(&url).json(&json!({
        "model": llm.model,
        "messages": [{"role": "user", "content": "回复 OK"}],
        "max_tokens": 16,
        "temperature": 0
    }));
    if !llm.api_key.trim().is_empty() {
        req = req.bearer_auth(llm.api_key.trim());
    }
    let resp = req
        .send()
        .with_context(|| format!("连接模型接口失败: {}", url))?;
    let status = resp.status();
    let body = resp.text()?;
    if !status.is_success() {
        return Err(anyhow!("模型接口返回错误 {}: {}", status, body));
    }
    Ok(format!("连接成功（{} / {}）", llm.model, status))
}

pub fn run_dream_all<F>(
    cfg: &TbrainConfig,
    opts: &DreamOptions,
    mut on_progress: F,
) -> Result<Vec<DreamProjectReport>>
where
    F: FnMut(DreamProgressEvent),
{
    let targets: Vec<&ProjectConfig> = match &opts.project_id {
        Some(pid) => cfg
            .projects
            .iter()
            .filter(|p| p.id == *pid || p.name.eq_ignore_ascii_case(pid))
            .collect(),
        None => cfg.projects.iter().collect(),
    };

    if targets.is_empty() {
        on_progress(DreamProgressEvent {
            stage: "done".into(),
            percent: 100,
            project_id: String::new(),
            project_name: String::new(),
            message: "没有需要整理的项目".into(),
            done: true,
            error: None,
        });
        return Ok(Vec::new());
    }

    let mut reports = Vec::new();
    let total = targets.len();
    for (idx, proj) in targets.iter().enumerate() {
        if opts.cancel.load(Ordering::Relaxed) {
            on_progress(DreamProgressEvent {
                stage: "cancelled".into(),
                percent: 100,
                project_id: proj.id.clone(),
                project_name: proj.name.clone(),
                message: "已由用户取消整理".into(),
                done: true,
                error: Some("cancelled".into()),
            });
            break;
        }
        let base_pct = ((idx * 100) / total) as u8;
        let report = run_dream_project(cfg, proj, opts, base_pct, total, &mut on_progress)?;
        reports.push(report);
    }

    on_progress(DreamProgressEvent {
        stage: "done".into(),
        percent: 100,
        project_id: String::new(),
        project_name: String::new(),
        message: format!("全部整理完成，共处理 {} 个项目", reports.len()),
        done: true,
        error: None,
    });
    Ok(reports)
}

fn run_dream_project<F>(
    cfg: &TbrainConfig,
    proj: &ProjectConfig,
    opts: &DreamOptions,
    base_pct: u8,
    total_projects: usize,
    on_progress: &mut F,
) -> Result<DreamProjectReport>
where
    F: FnMut(DreamProgressEvent),
{
    let store = ProjectStore::new(&cfg.memory_root, &proj.id, &proj.name);
    let _guard = store.lock()?;
    store.ensure_initialized()?;

    let emit = |on_p: &mut F, offset: u8, stage: &str, msg: String| {
        let span = 100u32 / (total_projects.max(1) as u32);
        let pct = ((base_pct as u32) + (span * (offset as u32)) / 100).min(99) as u8;
        on_p(DreamProgressEvent {
            stage: stage.into(),
            percent: pct,
            project_id: proj.id.clone(),
            project_name: proj.name.clone(),
            message: msg,
            done: false,
            error: None,
        });
    };

    emit(
        on_progress,
        10,
        "scan",
        format!("[{}] 正在扫描待合并变更与未剪辑会话...", proj.name),
    );

    let meta = store.load_index_meta()?;
    let pending = store.load_pending()?;
    let active = store.load_active_state()?;
    let grace = Duration::minutes(cfg.dream_schedule.active_session_grace_mins as i64);
    let now = Utc::now();

    let mut candidate_sessions = Vec::new();
    let mut skipped_active = 0usize;

    for s in &meta.sessions {
        let has_pending = pending.iter().any(|p| p.session_id == s.session_id);
        let needs_prune = s.dreamed_at.is_none() && s.pruned_rel_path.is_none();
        if !has_pending && !needs_prune {
            continue;
        }
        // Skip very recently active sessions unless force=true
        if !opts.force {
            let is_active = active.by_host_key.values().any(|rec| {
                rec.session_id == s.session_id
                    && DateTime::parse_from_rfc3339(&rec.last_activity_at)
                        .map(|t| now.signed_duration_since(t.with_timezone(&Utc)) < grace)
                        .unwrap_or(false)
            });
            if is_active {
                skipped_active += 1;
                continue;
            }
        }
        candidate_sessions.push(s.clone());
    }

    let mut report = DreamProjectReport {
        project_id: proj.id.clone(),
        project_name: proj.name.clone(),
        rules_count: meta.rules.len(),
        retired_rules_count: meta.retired_rules.len(),
        skipped_active,
        summary: "无待整理项".into(),
        ..Default::default()
    };
    if candidate_sessions.is_empty() {
        emit(
            on_progress,
            95,
            "skip",
            format!("[{}] 没有待整理的新会话或变更", proj.name),
        );
        return Ok(report);
    }
    let client = DreamClient::new(&cfg.llm, &opts.cancel)?;
    let mut processed = HashSet::new();
    let mut summaries = Vec::new();
    let mut batch_starts = vec![0];
    let mut batch_bytes = 0_u64;
    for (i, session) in candidate_sessions.iter().enumerate() {
        let bytes = store
            .resolve_memory_file(&session.raw_rel_path.replace('\\', "/"))
            .and_then(|path| Ok(fs::metadata(path)?.len()))
            .unwrap_or(0); // The batch reader reports any missing or unreadable file.
        let batch_start = *batch_starts.last().unwrap();
        if i > batch_start
            && (i - batch_start >= opts.batch_size.max(1)
                || batch_bytes.saturating_add(bytes) > 55_000)
        {
            batch_starts.push(i);
            batch_bytes = 0;
        }
        batch_bytes = batch_bytes.saturating_add(bytes);
    }
    batch_starts.push(candidate_sessions.len());
    let count = (batch_starts.len() - 1).min(if opts.max_batches == 0 {
        usize::MAX
    } else {
        opts.max_batches
    });
    for (index, bounds) in batch_starts.windows(2).take(count).enumerate() {
        let sessions = &candidate_sessions[bounds[0]..bounds[1]];
        let pending: Vec<_> = current_pending(&store.load_pending()?)
            .into_iter()
            .filter(|p| sessions.iter().any(|s| s.session_id == p.session_id))
            .cloned()
            .collect();
        emit(
            on_progress,
            (25 + index * 65 / count) as u8,
            "agent_start",
            format!(
                "[{}] 整理第 {}/{} 批，共 {} 场会话",
                proj.name,
                index + 1,
                count,
                sessions.len()
            ),
        );
        let batch = DreamBatch {
            store: &store,
            sessions,
            pending: &pending,
        };
        let mut outcome = run_fast_batch_resilient(&client, &batch, &mut report)?;
        let unresolved: Vec<_> = current_pending(&store.load_pending()?).into_iter()
            .filter(|p| outcome.extracted.contains(&p.session_id))
            .cloned()
            .collect();
        if opts.mode == DreamMode::Agent && !unresolved.is_empty() {
            let sessions: Vec<_> = sessions.iter()
                .filter(|session| outcome.extracted.contains(&session.session_id))
                .cloned().collect();
            let escalation = DreamBatch { store: &store, sessions: &sessions, pending: &unresolved };
            let summary = run_agent_batch(&client, &escalation, &outcome, &mut report, |step| {
                emit(
                    on_progress,
                    (25 + (index * 65 + step * 65 / 6) / count) as u8,
                    "agent_step",
                    format!(
                        "[{}] 第 {} 批微代理推理中（第 {} 步）",
                        proj.name,
                        index + 1,
                        step + 1
                    ),
                );
            })?;
            outcome.summary = format!("{}\n{summary}", outcome.summary);
        }
        let at = Utc::now().to_rfc3339();
        let mut current = store.load_index_meta()?;
        for session in &mut current.sessions {
            if outcome.reviewed.contains(&session.session_id) {
                session.dreamed_at = Some(at.clone());
            }
        }
        if !outcome.reviewed.is_empty() {
            store.write_index_and_meta(&current)?;
        }
        processed.extend(outcome.reviewed);
        summaries.push(outcome.summary);
        report.batches_run += 1;
    }
    let current = store.load_index_meta()?;
    report.sessions_processed = processed.len();
    report.rules_count = current.rules.len();
    report.retired_rules_count = current.retired_rules.len();
    report.summary = summaries.join("\n");
    emit(
        on_progress,
        98,
        "project_done",
        format!(
            "[{}] 审阅 {} 场会话，剪辑 {} 段，清理 {} 条待合并变更",
            proj.name, report.sessions_processed, report.pruned_blocks, report.pending_cleared
        ),
    );
    Ok(report)
}

struct DreamClient<'a> {
    client: reqwest::blocking::Client,
    url: String,
    config: &'a LlmConfig,
    cancel: &'a AtomicBool,
}

fn quota_exhausted(status: reqwest::StatusCode, body: &str) -> bool {
    let body = body.to_ascii_lowercase();
    status == reqwest::StatusCode::PAYMENT_REQUIRED
        || [
            "insufficient_quota",
            "quota exceeded",
            "exceeded your current quota",
            "insufficient balance",
            "billing",
            "account_deactivated",
            "credit balance",
        ]
        .iter()
        .any(|marker| body.contains(marker))
}

impl<'a> DreamClient<'a> {
    fn new(config: &'a LlmConfig, cancel: &'a AtomicBool) -> Result<Self> {
        if config.base_url.trim().is_empty() || config.model.trim().is_empty() {
            bail!("尚未配置 Dreaming 模型（请在设置中填写 base_url 与 model）");
        }
        Ok(Self {
            client: reqwest::blocking::Client::builder()
                .timeout(std::time::Duration::from_secs(config.timeout_secs.max(1)))
                .build()?,
            url: format!("{}/chat/completions", config.base_url.trim_end_matches('/')),
            config,
            cancel,
        })
    }

    fn complete(&self, mut request: Value, report: &mut DreamProjectReport) -> Result<Value> {
        request["model"] = json!(self.config.model);
        request["temperature"] = json!(0);
        let mut budget = request["max_tokens"].as_u64().unwrap_or(8192);
        request["max_tokens"] = json!(budget);
        let mut stripped_reasoning = false;
        for attempt in 0..=5 {
            if self.cancel.load(Ordering::Relaxed) {
                bail!("已取消");
            }
            let mut req = self.client.post(&self.url).json(&request);
            if !self.config.api_key.trim().is_empty() {
                req = req.bearer_auth(self.config.api_key.trim());
            }
            let response = req.send().context("调用 Dreaming 模型失败")?;
            let status = response.status();
            let body = response.text()?;
            let parsed = serde_json::from_str::<Value>(&body);
            if let Ok(message) = &parsed {
                let usage = |key: &str| message["usage"][key].as_u64().unwrap_or(0);
                report.prompt_tokens += usage("prompt_tokens");
                report.completion_tokens += usage("completion_tokens");
                report.total_tokens += usage("total_tokens");
            }
            // A successful completion can mention quota or billing as ordinary text.
            let api_error = parsed.as_ref().is_ok_and(|v| !v["error"].is_null());
            let has_message = parsed.as_ref().is_ok_and(|v| {
                v.pointer("/choices/0/message")
                    .is_some_and(Value::is_object)
            });
            if (!status.is_success() || api_error || !has_message) && quota_exhausted(status, &body)
            {
                bail!("QUOTA_EXHAUSTED: HTTP {status}: {body}");
            }
            if status.as_u16() == 400
                && !stripped_reasoning
                && request.get("reasoning_effort").is_some()
                && body.to_ascii_lowercase().contains("reasoning_effort")
            {
                request.as_object_mut().unwrap().remove("reasoning_effort");
                stripped_reasoning = true;
                continue;
            }
            if status.is_success() {
                let parsed = parsed.context("解析模型返回 JSON 失败")?;
                if api_error {
                    bail!("模型返回错误: {}", parsed["error"]);
                }
                let finish = parsed
                    .pointer("/choices/0/finish_reason")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                if matches!(finish, "content_filter" | "safety") {
                    bail!("CONTENT_FILTERED: 上游模型触发安全过滤 (finish_reason={finish})");
                }
                if finish == "length" && budget < 32768 && attempt < 5 {
                    budget = (budget * 2).min(32768);
                    request["max_tokens"] = json!(budget);
                    continue;
                }
                let msg = parsed
                    .pointer("/choices/0/message")
                    .cloned()
                    .ok_or_else(|| anyhow!("模型返回缺少 message 字段"))?;
                let has_tools = msg["tool_calls"].as_array().is_some_and(|a| !a.is_empty());
                let empty_text = string_field(&msg, "content").is_empty();
                if empty_text && !has_tools {
                    if attempt < 4 {
                        for _ in 0..(1 << attempt) {
                            if self.cancel.load(Ordering::Relaxed) {
                                bail!("已取消");
                            }
                            std::thread::sleep(std::time::Duration::from_millis(250));
                        }
                        continue;
                    }
                    bail!("EMPTY_CONTENT: 模型连续返回空内容 (finish_reason={finish})");
                }
                return Ok(msg);
            }
            if attempt < 4 && (status.as_u16() == 429 || status.is_server_error()) {
                for _ in 0..(1 << attempt) {
                    if self.cancel.load(Ordering::Relaxed) {
                        bail!("已取消");
                    }
                    std::thread::sleep(std::time::Duration::from_millis(250));
                }
            } else {
                bail!("模型返回错误 {status}: {body}");
            }
        }
        unreachable!("retry loop always returns");
    }
}

struct DreamBatch<'a> {
    store: &'a ProjectStore,
    sessions: &'a [SessionIndexEntry],
    pending: &'a [PendingChange],
}

fn current_pending(pending: &[PendingChange]) -> Vec<&PendingChange> {
    pending.iter().zip(pending_statuses(pending))
        .filter_map(|(p, status)| (status.status == FlagStatus::Current).then_some(p))
        .collect()
}

impl DreamBatch<'_> {
    fn includes(&self, id: &str) -> bool {
        self.sessions.iter().any(|s| s.session_id == id)
    }

    fn update(&self, args: &Value, report: &mut DreamProjectReport) -> Value {
        let mut args = args.clone();
        let mut out_of_batch = Vec::new();
        for key in ["session_titles", "session_facts"] {
            if let Some(items) = args.get_mut(key).and_then(Value::as_array_mut) {
                items.retain(|entry| {
                    let id = string_field(entry, "session_id");
                    if self.includes(id) {
                        return true;
                    }
                    out_of_batch
                        .push(json!({"session_id":id, "field":key, "error":"会话不在本批次"}));
                    false
                });
            }
        }
        let mut result = exec_update_rules_and_index(self.store, &args);
        if let Some(rejected) = result
            .get_mut("rejected_facts")
            .and_then(Value::as_array_mut)
        {
            rejected.extend(out_of_batch);
        }
        report.rules_rejected += result["rejected_rules"].as_array().map_or(0, Vec::len);
        report.facts_indexed += result["facts_indexed"].as_u64().unwrap_or(0) as usize;
        result
    }

    fn clear(
        &self,
        ids: &[String],
        report: &mut DreamProjectReport,
        resolved: &HashSet<String>,
    ) -> Value {
        let (out, cleared) = exec_clear_pending(self.store, self.pending, ids, resolved);
        report.pending_cleared += cleared;
        out
    }
}

#[derive(Default)]
struct BatchOutcome {
    reviewed: HashSet<String>,
    extracted: HashSet<String>,
    resolved: HashSet<String>,
    rejected_rules: Vec<Value>,
    summary: String,
}

fn run_agent_batch(
    client: &DreamClient<'_>,
    batch: &DreamBatch<'_>,
    extraction: &BatchOutcome,
    report: &mut DreamProjectReport,
    mut on_step: impl FnMut(usize),
) -> Result<String> {
    let mut messages = vec![
        json!({"role": "system", "content": TINY_AGENT_SYSTEM_PROMPT}),
        json!({"role": "user", "content": json!({
            "project": batch.store.project_name,
            "current_rules": batch.store.load_index_meta()?.rules,
            "pending_changes_newest_first": batch.pending,
            "sessions_to_review": batch.sessions,
            "rejected_rules": extraction.rejected_rules,
        }).to_string()}),
    ];
    let tools = build_tiny_agent_tools();
    let mut summary = "整理完成".into();
    let mut resolved = extraction.resolved.clone();
    let mut can_clear = extraction.rejected_rules.is_empty();
    for step in 0..6 {
        on_step(step);
        let message = client.complete(
            json!({"reasoning_effort": "low", "messages": messages, "tools": tools, "tool_choice": "auto"}),
            report,
        )?;
        messages.push(message.clone());
        let Some(calls) = message["tool_calls"]
            .as_array()
            .filter(|calls| !calls.is_empty())
        else {
            let content = string_field(&message, "content");
            if !content.is_empty() {
                summary = content.to_string();
            }
            break;
        };
        // Register provenance before pruning when the model returns both tools in one turn.
        let mut outputs = HashMap::new();
        for (i, call) in calls
            .iter()
            .enumerate()
            .filter(|(_, call)| call["function"]["name"] == "update_rules_and_index")
        {
            let out =
                match serde_json::from_str::<Value>(string_field(&call["function"], "arguments")) {
                    Ok(args) if args.is_object() => batch.update(&args, report),
                    _ => json!({"ok":false, "error":"无效的工具参数 JSON"}),
                };
            can_clear = update_is_clean(&out);
            resolved.extend(resolved_pending(&out));
            outputs.insert(i, out);
        }
        for (i, call) in calls.iter().enumerate() {
            let function = &call["function"];
            let name = string_field(function, "name");
            let output = if let Some(out) = outputs.remove(&i) {
                out
            } else if let Ok(args) =
                serde_json::from_str::<Value>(string_field(function, "arguments"))
            {
                let sid = string_field(&args, "session_id");
                match name {
                    "read_session" | "apply_prune" if !batch.includes(sid) => {
                        json!({"ok": false, "error": "会话不在本批次"})
                    }
                    "read_session" => exec_read_session(batch.store, sid),
                    "apply_prune" => {
                        match serde_json::from_value::<Vec<PruneRange>>(args["deletes"].clone()) {
                            Ok(ranges) => match batch.store.apply_deterministic_prune(sid, &ranges)
                            {
                                Ok(res) => {
                                    report.pruned_blocks += res.removed_blocks;
                                    json!({"ok": true, "result": res})
                                }
                                Err(err) => json!({"ok": false, "error": err.to_string()}),
                            },
                            Err(err) => json!({"ok": false, "error": err.to_string()}),
                        }
                    }
                    "clear_pending" if !can_clear => {
                        json!({"ok":false, "error":"请先完成规则与事实校验"})
                    }
                    "clear_pending" => {
                        match serde_json::from_value::<Vec<String>>(args["ids"].clone()) {
                            Ok(ids) => batch.clear(&ids, report, &resolved),
                            Err(err) => json!({"ok": false, "error": err.to_string()}),
                        }
                    }
                    "suggest_hardening" => exec_suggest_hardening(batch.store, &args),
                    other => json!({"ok":false, "error":format!("未授权的工具: {other}")}),
                }
            } else {
                json!({"ok":false, "error":"无效的工具参数 JSON"})
            };
            messages.push(
                json!({"role":"tool", "tool_call_id":call["id"], "content":output.to_string()}),
            );
        }
    }
    if can_clear {
        let out = batch.clear(&[], report, &resolved);
        if out["ok"] != true {
            bail!("清理待合并变更失败: {out}");
        }
    }
    Ok(summary)
}

const FAST_BATCH_PROMPT: &str = r#"You are Tbrain's lightweight memory consolidator. Read each session's user blocks (`U#`) and assistant previews (`A#`), extract concise atomic facts and durable rules supported by the user's statements or explicit decisions, resolve pending rule changes, and optionally prune purely redundant assistant chatter. Return ONLY a single valid JSON object (no commentary outside JSON):
{"session_titles":[{"session_id":"...","title":"concise topic title"}],
 "session_facts":[{"session_id":"...","entities":["entity1"],"facts":[{"text":"concise atomic fact","source_ref":"sessions/...md#U1","quote":"verbatim evidence","event_date":"YYYY-MM-DD","topics":["topic1","topic2"]}]}],
 "topic_aliases":[{"canonical":"hobbies","aliases":["crafts","leisure"]}],
 "upsert_rules":[{"id":"...","text":"...","source_ref":"sessions/...md#A5+U6","quote":"verbatim evidence","supersedes_rule_id":"optional existing rule ID"}],
 "retire_rules":[{"id":"...","superseded_by":"...","reason":"..."}],
 "prunes":[{"session_id":"...","deletes":[{"start_block":"A1","end_block":"A1","reason":"..."}]}],
 "clear_pending_ids":[],"summary":"one-line summary"}

Rules:
1. Language match: write every `title`, `entities`, and `facts[].text` in the same primary language as that session's user messages.
2. Fidelity over speculation: extract durable facts, decisions, constraints, and preferences directly stated in user blocks, preserving exact names, numbers, units, negation, and temporal qualifiers. Omit anything not directly supported by the text.
3. Strict speaker isolation: use the exact session path plus `#U<n>` for a direct user statement, or `#A<m>+U<n>` for a concrete assistant proposal explicitly ratified or selected in the first user turn after it. A standalone `#A<m>` is forbidden. Omit unconfirmed suggestions, mere acknowledgments, and pasted third-party claims as evidence of a user's intent. Every fact and rule requires a verbatim quote of at most 80 characters that anchors the claim in the cited text.
4. Dates: include `event_date` (`YYYY-MM-DD`) only when a concrete calendar date is explicitly stated or unambiguously anchored to that session's `date`, while keeping the original wording in `text`; otherwise omit `event_date`.
5. Resolve each listed `pending` change independently. Superseded changes are omitted. A revoke has no replacement; use `retire_rules` for a revoke with a target rule.
6. Use `upsert_rules` only for durable cross-session project rules, preferences, and constraints. Record one-off task instructions and per-run thresholds only in `session_facts`.
7. Cover all major session topics in the title. Use `entities` for concrete named entities such as tools, systems, or domain concepts, beyond speaker names. Each fact may have 1–2 concise general category labels in `topics`, e.g. pottery → hobbies, crafts; PostgreSQL → database, architecture. Reuse labels from `existing_topics` whenever applicable. Optionally propose equivalent labels in `topic_aliases` when they should retrieve the same topic.
8. Conservative pruning: only prune `A#` blocks that are clearly pure repetition or filler. Never prune any `U#` block or any block carrying concrete facts, numbers, recommendations, or decisions. Use `[]` when there are no entries."#;

#[derive(Deserialize)]
struct BatchPrune {
    session_id: String,
    deletes: Vec<PruneRange>,
}

fn escape_raw_control_chars_in_strings(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut in_str = false;
    let mut escaped = false;
    for ch in raw.chars() {
        if in_str {
            if escaped {
                out.push(ch);
                escaped = false;
            } else if ch == '\\' {
                out.push(ch);
                escaped = true;
            } else if ch == '"' {
                out.push(ch);
                in_str = false;
            } else if ch == '\n' {
                out.push_str("\\n");
            } else if ch == '\r' {
                out.push_str("\\r");
            } else if ch == '\t' {
                out.push_str("\\t");
            } else if (ch as u32) < 0x20 {
                out.push(' ');
            } else {
                out.push(ch);
            }
        } else {
            if ch == '"' {
                in_str = true;
            }
            out.push(ch);
        }
    }
    out
}

fn parse_batch_plan(content: &str) -> Result<Value> {
    let content = content.trim();
    let fence_marker = "```";
    let body = if let Some(fence) = content.strip_prefix(fence_marker) {
        let (_, inner) = fence
            .split_once('\n')
            .ok_or_else(|| anyhow!("缺少 JSON 内容"))?;
        inner
            .trim_end()
            .strip_suffix(fence_marker)
            .unwrap_or(inner)
            .trim()
    } else {
        content
    };
    let try_parse = |s: &str| -> std::result::Result<Value, serde_json::Error> {
        serde_json::from_str(s).or_else(|first_err| {
            if let Some(start) = s.find('{') {
                match serde_json::Deserializer::from_str(&s[start..])
                    .into_iter::<Value>()
                    .next()
                {
                    Some(Ok(v)) => Ok(v),
                    _ => Err(first_err),
                }
            } else {
                Err(first_err)
            }
        })
    };
    let mut plan: Value = try_parse(body)
        .or_else(|_| try_parse(&escape_raw_control_chars_in_strings(body)))
        .context("解析 FastBatch JSON 失败")?;
    let Some(obj) = plan.as_object_mut() else {
        bail!("FastBatch 必须返回 JSON 对象");
    };
    if obj
        .get("summary")
        .and_then(Value::as_str)
        .is_none_or(|s| s.trim().is_empty())
    {
        obj.insert("summary".into(), json!("整理完成"));
    }
    Ok(plan)
}

fn run_fast_batch_resilient(
    client: &DreamClient<'_>,
    batch: &DreamBatch<'_>,
    report: &mut DreamProjectReport,
) -> Result<BatchOutcome> {
    match run_fast_batch(client, batch, report) {
        Ok(res) => Ok(res),
        Err(err) => {
            let msg = err.to_string();
            let filtered_or_empty = msg.starts_with("CONTENT_FILTERED:")
                || msg.starts_with("EMPTY_CONTENT:");
            if batch.sessions.len() == 1 && filtered_or_empty {
                let sid = batch.sessions[0].session_id.clone();
                report.skipped_filtered += 1;
                let mut rev = HashSet::new();
                if msg.starts_with("CONTENT_FILTERED:") {
                    rev.insert(sid.clone());
                }
                return Ok(BatchOutcome {
                    reviewed: rev,
                    summary: format!("保留原话并跳过受限会话 {sid} ({msg})"),
                    ..Default::default()
                });
            }
            let splittable = filtered_or_empty
                || msg.contains("JSON")
                || msg.contains("缺少")
                || msg.contains("timeout")
                || msg.contains("timed out");
            if msg.starts_with("QUOTA_EXHAUSTED:")
                || msg.contains("已取消")
                || batch.sessions.len() <= 1
                || !splittable
            {
                return Err(err);
            }
            // Auto-split large batch in half on malformed/truncated JSON output so no session fails.
            let mid = batch.sessions.len() / 2;
            let (left_s, right_s) = batch.sessions.split_at(mid);
            let left_p: Vec<_> = batch
                .pending
                .iter()
                .filter(|p| left_s.iter().any(|s| s.session_id == p.session_id))
                .cloned()
                .collect();
            let right_p: Vec<_> = batch
                .pending
                .iter()
                .filter(|p| right_s.iter().any(|s| s.session_id == p.session_id))
                .cloned()
                .collect();
            let mut left = run_fast_batch_resilient(
                client,
                &DreamBatch { store: batch.store, sessions: left_s, pending: &left_p },
                report,
            )?;
            let right = run_fast_batch_resilient(
                client,
                &DreamBatch { store: batch.store, sessions: right_s, pending: &right_p },
                report,
            )?;
            left.reviewed.extend(right.reviewed);
            left.extracted.extend(right.extracted);
            left.resolved.extend(right.resolved);
            left.rejected_rules.extend(right.rejected_rules);
            left.summary = format!("{}; {}", left.summary, right.summary);
            Ok(left)
        }
    }
}

fn run_fast_batch(
    client: &DreamClient<'_>,
    batch: &DreamBatch<'_>,
    report: &mut DreamProjectReport,
) -> Result<BatchOutcome> {
    let store = batch.store;
    let mut sessions = Vec::new();
    let mut blocks_by_session = HashMap::new();
    for entry in batch.sessions {
        let parsed = read_and_parse_session(
            &store.resolve_memory_file(&entry.raw_rel_path.replace('\\', "/"))?,
        )?;
        let protected = store.protected_blocks_for_session(&entry.session_id)?;
        let blocks: Vec<_> = parsed
            .blocks
            .iter()
            .enumerate()
            .map(|(i, b)| {
                let text = if b.role == "user" {
                    b.content.clone()
                } else {
                    let short_reply = parsed.blocks.get(i + 1).is_some_and(|next| {
                        next.role == "user" && next.content.chars().take(121).count() <= 120
                    });
                    b.content.chars().take(if short_reply { 4_000 } else { 280 }).collect()
                };
                json!({"block_id": b.block_id, "role": b.role, "timestamp": b.timestamp,
                "content": text, "total_chars": b.content.chars().count()})
            })
            .collect();
        sessions.push(json!({"session_id":entry.session_id, "date":entry.date, "title":entry.title,
            "path":entry.raw_rel_path, "blocks":blocks, "protected_blocks":protected, "change_lines":parsed.change_lines}));
        blocks_by_session.insert(entry.session_id.as_str(), parsed.blocks);
    }
    let payload = json!({
        "reasoning_effort": "low",
        "messages": [
            {"role":"system","content":FAST_BATCH_PROMPT},
            {"role":"user","content":json!({
                "sessions":sessions,
                "rules":store.load_index_meta()?.rules,
                "pending":batch.pending,
                "existing_topics":store.top_canonical_topics(50).into_iter().map(|(topic, count)|
                    json!({"canonical":topic,"session_count":count})).collect::<Vec<_>>()
            }).to_string()}
        ]
    });
    let mut plan = {
        let message = client.complete(payload.clone(), report)?;
        match parse_batch_plan(string_field(&message, "content")) {
            Ok(p) => p,
            Err(_) => {
                let retry_msg = client.complete(payload, report)?;
                parse_batch_plan(string_field(&retry_msg, "content"))?
            }
        }
    };
    // FastBatch only accepts incremental rule operations.
    plan.as_object_mut().unwrap().remove("rules");
    let prunes: Vec<BatchPrune> = if plan["prunes"].is_null() {
        Vec::new()
    } else {
        serde_json::from_value::<Vec<BatchPrune>>(plan["prunes"].clone()).unwrap_or_default()
    };
    let pending_ids: Vec<String> = if plan["clear_pending_ids"].is_null() {
        Vec::new()
    } else {
        serde_json::from_value::<Vec<String>>(plan["clear_pending_ids"].clone()).unwrap_or_default()
    };
    let mut ranges_by_session: HashMap<&str, Vec<PruneRange>> = HashMap::new();
    for prune in &prunes {
        let Some(blocks) = blocks_by_session.get(prune.session_id.as_str()) else {
            continue;
        };
        for range in &prune.deletes {
            let start = blocks.iter().position(|b| b.block_id == range.start_block);
            let end = blocks.iter().position(|b| b.block_id == range.end_block);
            // Strictly skip any invalid range or any range touching user blocks instead of failing the whole batch.
            if matches!((start, end), (Some(a), Some(b)) if a <= b && blocks[a..=b].iter().all(|block| block.role == "assistant"))
            {
                ranges_by_session
                    .entry(&prune.session_id)
                    .or_default()
                    .push(range.clone());
            }
        }
    }
    let result = batch.update(&plan, report);
    if result["ok"] != true {
        bail!("FastBatch 索引写入失败: {result}");
    }
    for (sid, ranges) in ranges_by_session {
        if !ranges.is_empty() {
            report.pruned_blocks += store
                .apply_deterministic_prune(sid, &ranges)?
                .removed_blocks;
        }
    }
    let reviewed: HashSet<_> = batch
        .sessions
        .iter()
        .map(|s| s.session_id.clone())
        .collect();
    let resolved = resolved_pending(&result).collect();
    if update_is_clean(&result) {
        let cleared = batch.clear(&pending_ids, report, &resolved);
        if cleared["ok"] != true {
            bail!("FastBatch 清理待合并变更失败: {cleared}");
        }
    }
    Ok(BatchOutcome {
        extracted: reviewed.clone(),
        reviewed,
        resolved,
        rejected_rules: result["rejected_rules"].as_array().cloned().unwrap_or_default(),
        summary: string_field(&plan, "summary").to_string(),
    })
}

fn resolved_pending(result: &Value) -> impl Iterator<Item = String> + '_ {
    result["resolved_pending_ids"].as_array().into_iter().flatten()
        .filter_map(Value::as_str)
        .map(str::to_string)
}

fn update_is_clean(result: &Value) -> bool {
    result["ok"] == true
        && ["rejected_rules", "rejected_facts"]
            .iter()
            .all(|&key| result[key].as_array().is_some_and(Vec::is_empty))
}

fn string_field<'a>(value: &'a Value, key: &str) -> &'a str {
    value[key].as_str().unwrap_or("").trim()
}

fn exec_read_session(store: &ProjectStore, session_id: &str) -> Value {
    let Ok(meta) = store.load_index_meta() else {
        return json!({ "ok": false, "error": "读取索引失败" });
    };
    let Some(entry) = meta.sessions.iter().find(|s| s.session_id == session_id) else {
        return json!({ "ok": false, "error": format!("找不到会话 {}", session_id) });
    };
    match store
        .resolve_memory_file(&entry.raw_rel_path.replace('\\', "/"))
        .and_then(|path| read_and_parse_session(&path))
    {
        Ok(parsed) => {
            let protected: Vec<String> = store
                .protected_blocks_for_session(session_id)
                .unwrap_or_default()
                .into_iter()
                .collect();
            json!({
                "ok": true,
                "session_id": parsed.session_id,
                "raw_rel_path": entry.raw_rel_path,
                "change_lines": parsed.change_lines,
                "protected_blocks": protected,
                "blocks": parsed.blocks
            })
        }
        Err(e) => json!({ "ok": false, "error": e.to_string() }),
    }
}

fn exec_update_rules_and_index(store: &ProjectStore, args: &Value) -> Value {
    let outcome = update_rules_and_index(store, args);
    match outcome {
        Ok(result) => result,
        Err(err) => json!({"ok": false, "error": err.to_string()}),
    }
}

fn verify_dream_source(
    store: &ProjectStore,
    source_ref: &str,
    text: &str,
    quote: Option<&str>,
    anchored_year: Option<&str>,
) -> Result<(String, MessageBlock, String)> {
    let (path, mut blocks) = store.validated_source_blocks(source_ref, true).map_err(|e| anyhow!(e))?;
    let ids: Vec<_> = blocks.iter().map(|block| block.block_id.as_str()).collect();
    let source_ref = format!("{path}#{}", ids.join("+"));
    let user = blocks.pop().expect("verified source has a user block");
    let source_text = blocks.first().map(|assistant| format!("{}\n{}", assistant.content, user.content));
    let source_text = source_text.as_deref().unwrap_or(&user.content);
    match anchored_year {
        Some(_) => verify_extractive_anchor_with_year(source_text, text, quote, anchored_year),
        None => verify_extractive_anchor(source_text, text, quote),
    }.map_err(|e| anyhow!(e))?;
    Ok((source_ref, user, collapse_whitespace(quote.unwrap_or_default())))
}

fn pending_matches_source(pending: &PendingChange, source: &str) -> bool {
    let pending_path = pending.session_rel_path.replace('\\', "/");
    parse_source_ref_blocks(source).is_some_and(|(path, blocks)| {
        path == pending_path && blocks.last().map(String::as_str) == Some(pending.block_id.as_str())
    })
}

fn update_rules_and_index(store: &ProjectStore, args: &Value) -> Result<Value> {
    let mut meta = store.load_index_meta()?;
    let all_pending = store.load_pending()?;
    let statuses = pending_statuses(&all_pending);
    let pending: Vec<_> = all_pending.iter().zip(&statuses)
        .filter_map(|(p, status)| (status.status == FlagStatus::Current).then_some(p))
        .collect();
    let active_sources: HashSet<_> = pending.iter().filter(|p| p.kind != ChangeKind::Revoke)
        .map(|p| p.source_ref()).collect();
    let inactive: HashSet<_> = all_pending.iter().zip(&statuses)
        .filter(|(p, status)| status.in_chain
            && (status.status == FlagStatus::Superseded || p.kind == ChangeKind::Revoke))
        .map(|(p, _)| p.source_ref())
        .collect();
    for key in [
        "upsert_rules",
        "retire_rules",
        "session_facts",
        "session_titles",
    ] {
        if args.get(key).is_some_and(|v| !v.is_array()) {
            bail!("{key} 必须为数组");
        }
    }
    if args.get("rules").is_some() {
        bail!("请使用 upsert_rules 和 retire_rules 逐条更新规则");
    }
    let now = Utc::now();
    let updated_at = now.with_timezone(&Local).date_naive().to_string();
    let mut rejected_rules = Vec::new();
    let mut rejected_facts = Vec::new();
    let mut resolved = HashSet::new();
    let mut composite_sources = HashSet::new();
    for item in args["upsert_rules"].as_array().into_iter().flatten() {
        let id = string_field(item, "id");
        let text = string_field(item, "text");
        let source = string_field(item, "source_ref");
        if parse_source_ref_blocks(source).is_some_and(|(path, blocks)| {
            let user_source = format!("{path}#{}", blocks.last().unwrap());
            !active_sources.contains(&user_source)
                && (inactive.contains(&user_source) || meta.inactive_rule_sources.contains(&user_source))
        }) {
            continue;
        }
        if id.is_empty() || text.is_empty() {
            rejected_rules.push(json!({"id":id, "source_ref":source, "error":"规则缺少 id 或 text"}));
            continue;
        }
        let (source, user, quote) = match verify_dream_source(store, source, text, item["quote"].as_str(), None) {
            Ok(evidence) => evidence,
            Err(error) => {
                rejected_rules.push(json!({"id":id, "source_ref":source, "error":error.to_string()}));
                continue;
            }
        };
        let basis = source_ref_basis(&source);
        let current = meta.rules.iter().find(|rule| rule.id == id);
        let supersedes = item["supersedes_rule_id"].as_str().map(str::trim)
            .filter(|target| !target.is_empty() && meta.rules.iter().any(|rule| rule.id == *target))
            .or(current.map(|rule| rule.id.as_str()));
        let target = supersedes.unwrap_or(id);
        let tagged = pending.iter().find(|p| p.target_rule.as_deref() == Some(target));
        let matching_change = tagged.filter(|p| p.kind != ChangeKind::Revoke && pending_matches_source(p, &source))
            .filter(|_| current.is_none() || target == id);
        let new_rule_change = pending.iter().find(|p| {
            p.target_rule.is_none()
                && (p.kind == ChangeKind::NewRule || p.supersedes.is_some() && p.kind != ChangeKind::Revoke)
                && pending_matches_source(p, &source)
        });
        let identical = current.is_some_and(|rule| {
            rule.text == text && rule.source_ref == source && rule.quote.as_deref() == Some(&quote)
        }) && supersedes == Some(id);
        if identical {
            if let Some(change) = matching_change.or(new_rule_change) {
                resolved.insert(change.id.clone());
            }
            continue;
        }
        let mut reasons = Vec::new();
        if basis == "user_ratified" {
            reasons.push("用户确认的助手提议");
            composite_sources.insert(source.clone());
        }
        if is_pasted_content(&user.content) {
            reasons.push("用户块包含大段粘贴内容");
        }
        if supersedes.is_some() && matching_change.is_none() {
            reasons.push("修改现有规则缺少匹配的用户打标");
        }
        let supersedes = supersedes.map(str::to_string);
        if reasons.is_empty() {
            if let Some(change) = matching_change.or(new_rule_change) {
                resolved.insert(change.id.clone());
            }
            let rule = LongTermRule {
                id: id.into(), text: text.into(), source_ref: source, basis: basis.into(),
                quote: Some(quote), updated_at: updated_at.clone(),
                ..Default::default()
            };
            let replaced = supersedes.is_some_and(|target| {
                meta.retire_rule(&target, Some(id.into()), Some("用户打标更新规则".into()), now)
            });
            if replaced {
                RuleAction::Replace {
                    retired: meta.retired_rules.last().unwrap().clone(), rule: rule.clone(),
                }.record(store)?;
            } else if meta.retired_rules.iter().any(|old| old.id == id) {
                // A later use of the same ID must survive replay of an earlier retirement.
                RuleAction::Reinstate { rule: rule.clone() }.record(store)?;
            } else {
                // Every rule needs a decision, or a rebuilt index cannot bring it back.
                RuleAction::Add { rule: rule.clone() }.record(store)?;
            }
            meta.rules.push(rule);
            meta.candidate_rules.retain(|rule| rule.id != id);
        } else {
            let candidate = CandidateRule {
                id: id.into(), text: text.into(), source_ref: source, basis: basis.into(),
                quote: Some(quote), reason: reasons.join("；"), supersedes_rule_id: supersedes,
                created_at: now.to_rfc3339(),
            };
            if let Some(existing) = meta.candidate_rules.iter_mut().find(|rule| rule.id == id) {
                *existing = candidate;
            } else {
                meta.candidate_rules.push(candidate);
            }
        }
    }
    for item in args["retire_rules"].as_array().into_iter().flatten() {
        let id = item.as_str().unwrap_or_else(|| string_field(item, "id"));
        let superseded_by = item["superseded_by"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let change = pending.iter().find(|p| p.target_rule.as_deref() == Some(id));
        let authorized = change.filter(|p| match (&superseded_by, &p.kind) {
            (None, ChangeKind::Revoke) => true,
            (Some(replacement), ChangeKind::Conflict) => meta.rules.iter().any(|rule| {
                rule.id == *replacement && pending_matches_source(p, &rule.source_ref)
            }),
            _ => false,
        });
        let already_retired = meta.retired_rules.iter().any(|rule| {
            rule.id == id && rule.superseded_by == superseded_by
        });
        if let Some(change) = authorized {
            let changed = superseded_by.as_deref() != Some(id)
                && meta.retire_rule(id, superseded_by, item["reason"].as_str().map(str::to_string), now);
            if changed {
                let retired = meta.retired_rules.last().unwrap().clone();
                match meta.rules.iter().find(|rule| Some(&rule.id) == retired.superseded_by.as_ref()) {
                    Some(rule) => RuleAction::Replace { retired, rule: rule.clone() },
                    None => RuleAction::Revoke { retired },
                }.record(store)?;
            }
            if changed || already_retired {
                resolved.insert(change.id.clone());
                continue;
            }
        }
        rejected_rules.push(json!({"id":id, "error":"退役需要匹配的用户打标；替代规则须先生效"}));
    }

    let mut facts_indexed = 0;
    for group in args["session_facts"].as_array().into_iter().flatten() {
        let sid = string_field(group, "session_id");
        let Some(entry) = meta.sessions.iter_mut().find(|s| s.session_id == sid) else {
            rejected_facts.push(json!({"session_id":sid, "error":"找不到事实所属会话"}));
            continue;
        };
        let Some(facts) = group["facts"].as_array() else {
            rejected_facts.push(json!({"session_id":sid, "error":"facts 必须为数组"}));
            continue;
        };
        let mut accepted_for_session = 0usize;
        for item in facts {
            let fact = (|| -> Result<SessionFact> {
                let mut fields = item.clone();
                let topics = fields
                    .as_object_mut()
                    .and_then(|fields| fields.remove("topics"));
                let mut fact: SessionFact = serde_json::from_value(fields)?;
                fact.text = fact.text.trim().to_string();
                if fact.text.is_empty() {
                    bail!("事实缺少 text");
                }
                let anchored_year = if let Some(date) = &fact.event_date {
                    let parsed = chrono::NaiveDate::parse_from_str(date, "%Y-%m-%d")?;
                    if parsed.to_string() != *date {
                        bail!("event_date 必须为 YYYY-MM-DD");
                    }
                    date.get(..4).filter(|year| entry.date.starts_with(year))
                } else {
                    None
                };
                let (source, _, quote) = verify_dream_source(
                    store, &fact.source_ref, &fact.text, fact.quote.as_deref(), anchored_year,
                )?;
                if source.split_once('#').map(|(path, _)| path) != Some(entry.raw_rel_path.replace('\\', "/").as_str()) {
                    bail!("事实来源不属于该会话");
                }
                fact.basis = source_ref_basis(&source).into();
                fact.source_ref = source;
                fact.quote = Some(quote);
                let mut seen = HashSet::new();
                fact.topics = topics
                    .as_ref()
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .map(normalize_topic)
                    .filter(|topic| !topic.is_empty() && seen.insert(topic.clone()))
                    .take(4)
                    .collect();
                Ok(fact)
            })();
            match fact {
                Ok(fact) => {
                    accepted_for_session += 1;
                    if fact.basis == "user_ratified" {
                        composite_sources.insert(fact.source_ref.clone());
                    }
                    if let Some(old) = entry.key_facts.iter_mut().find(|old| old.text == fact.text && old.source_ref == fact.source_ref) {
                        let mut fact = fact;
                        if fact.event_date.is_none() {
                            fact.event_date.clone_from(&old.event_date);
                        }
                        if fact.topics.is_empty() {
                            fact.topics.clone_from(&old.topics);
                        }
                        if *old != fact {
                            *old = fact;
                            facts_indexed += 1;
                        }
                    } else {
                        entry.key_facts.push(fact);
                        facts_indexed += 1;
                    }
                }
                Err(err) => rejected_facts.push(json!({"session_id":sid,"source_ref":item["source_ref"],"error":err.to_string()})),
            }
        }
        if accepted_for_session > 0 {
            entry.merge_entities(
                group["entities"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .map(str::trim)
                    .map(str::to_string),
            );
        }
    }
    for item in args["session_titles"].as_array().into_iter().flatten() {
        let sid = string_field(item, "session_id");
        let title = string_field(item, "title")
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        if let Some(session) = meta.sessions.iter_mut().find(|s| s.session_id == sid) {
            if !title.is_empty() {
                session.title = title;
            }
        }
    }
    // A later arbitration may cite an assistant block omitted by an earlier prune.
    // Use the raw view until pruning is regenerated with the newly protected source.
    for (path, blocks) in composite_sources.iter().filter_map(|source| parse_source_ref_blocks(source)) {
        if let Some(entry) = meta.sessions.iter_mut().find(|s| s.raw_rel_path.replace('\\', "/") == path) {
            if let Some(pruned) = &entry.pruned_rel_path {
                let retained = store.resolve_memory_file(pruned)
                    .and_then(|file| read_and_parse_session(&file))
                    .is_ok_and(|parsed| parsed.blocks.iter().any(|block| block.block_id == blocks[0]));
                if !retained {
                    entry.pruned_rel_path = None;
                }
            }
        }
    }
    let aliases: Vec<_> = args["topic_aliases"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|item| {
            let canonical = item["canonical"].as_str()?.to_string();
            let aliases = item["aliases"]
                .as_array()?
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect();
            Some((canonical, aliases))
        })
        .collect();
    store.merge_topic_aliases(&aliases)?;
    store.write_index_and_meta(&meta)?;
    let mut resolved: Vec<_> = resolved.into_iter().collect();
    resolved.sort();
    Ok(json!({
        "ok": true,
        "rules_count": meta.rules.len(),
        "rejected_rules": rejected_rules,
        "rejected_facts": rejected_facts,
        "facts_indexed": facts_indexed,
        "resolved_pending_ids": resolved,
    }))
}

fn exec_clear_pending(
    store: &ProjectStore,
    batch_pending: &[PendingChange],
    ids: &[String],
    resolved: &HashSet<String>,
) -> (Value, usize) {
    if batch_pending.is_empty() {
        return (json!({"ok": true, "cleared": 0}), 0);
    }
    let Ok(mut pending) = store.load_pending() else {
        return (json!({ "ok": false, "error": "读取 pending 失败" }), 0);
    };
    let statuses = pending_statuses(&pending);
    let batch_ids: HashSet<_> = batch_pending.iter().map(|p| p.id.as_str()).collect();
    let cleared_tails: HashSet<_> = pending.iter().zip(&statuses)
        .filter(|(p, status)| {
            batch_ids.contains(p.id.as_str()) && status.status == FlagStatus::Current
                && ((resolved.contains(&p.id) && (status.in_chain || ids.contains(&p.id)))
                    || (status.in_chain && p.kind == ChangeKind::Revoke
                        && p.supersedes.is_some() && p.target_rule.is_none()))
        })
        .map(|(p, _)| p.id.as_str())
        .collect();
    if cleared_tails.is_empty() {
        return (json!({"ok": true, "cleared": 0}), 0);
    }
    let active_sources: HashSet<_> = pending.iter().zip(&statuses)
        .filter(|(p, status)| status.status == FlagStatus::Current && p.kind != ChangeKind::Revoke)
        .map(|(p, _)| p.source_ref()).collect();
    let mut inactive_sources = Vec::new();
    let mut records = std::collections::BTreeMap::<&str, Vec<String>>::new();
    let at = Utc::now().to_rfc3339();
    let cleared_ids: HashSet<_> = pending.iter().zip(&statuses).filter_map(|(p, status)| {
        if status.superseded_by.is_some_and(|id| cleared_tails.contains(id))
            || cleared_tails.contains(p.id.as_str())
        {
            let outcome = if status.status == FlagStatus::Superseded {
                "SUPERSEDED"
            } else if p.kind == ChangeKind::Revoke {
                "WITHDRAWN"
            } else {
                "MERGED"
            };
            let mut line = format!("- [{outcome} | {} | {at}]", p.id);
            if status.in_chain && (status.status == FlagStatus::Superseded || p.kind == ChangeKind::Revoke)
                && !active_sources.contains(&p.source_ref())
            {
                inactive_sources.push(p.source_ref());
                line.push_str(" | 来源失效");
            }
            records.entry(&p.session_rel_path).or_default().push(line);
            Some(p.id.clone())
        } else {
            None
        }
    }).collect();
    for (path, lines) in records {
        if let Err(err) = store.append_session_records(path, &lines.join("\n")) {
            return (json!({"ok": false, "error":err.to_string()}), 0);
        }
    }
    if !inactive_sources.is_empty() {
        // Save inactive sources before dropping pending IDs so later batches cannot revive them.
        let save = (|| -> Result<()> {
            let mut meta = store.load_index_meta()?;
            meta.inactive_rule_sources.extend(inactive_sources);
            store.write_index_and_meta(&meta)
        })();
        if let Err(err) = save {
            return (json!({"ok": false, "error":err.to_string()}), 0);
        }
    }
    let before = pending.len();
    pending.retain(|p| !cleared_ids.contains(&p.id));
    let cleared = before - pending.len();
    match store.save_pending(&mut pending) {
        Ok(()) => (
            json!({ "ok": true, "cleared": cleared, "remaining": pending.len() }),
            cleared,
        ),
        Err(e) => (json!({ "ok": false, "error": e.to_string() }), 0),
    }
}

fn exec_suggest_hardening(store: &ProjectStore, args: &Value) -> Value {
    let rule_id = args
        .get("rule_id")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim();
    let symptom = args
        .get("symptom")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim();
    let suggested_kind = args
        .get("suggested_kind")
        .and_then(|v| v.as_str())
        .unwrap_or("check")
        .trim();
    let suggested_snippet = args
        .get("suggested_snippet")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim();
    if rule_id.is_empty() || symptom.is_empty() {
        return json!({ "ok": false, "error": "缺少 rule_id 或 symptom" });
    }
    let mut items = load_hardening_suggestions(store);
    items.retain(|i| i.rule_id != rule_id);
    items.insert(
        0,
        HardeningSuggestion {
            id: format!("hdn_{}", &uuid::Uuid::new_v4().simple().to_string()[..6]),
            rule_id: rule_id.to_string(),
            symptom: symptom.to_string(),
            suggested_kind: suggested_kind.to_string(),
            suggested_snippet: suggested_snippet.to_string(),
            created_at: Utc::now().to_rfc3339(),
        },
    );
    match save_hardening_suggestions(store, &items) {
        Ok(()) => json!({ "ok": true, "total": items.len() }),
        Err(e) => json!({ "ok": false, "error": e.to_string() }),
    }
}

fn build_tiny_agent_tools() -> Value {
    json!([
        {
            "type": "function",
            "function": {
                "name": "read_session",
                "description": "读取指定会话的原话块列表（含块号 U#/A#、变更区、受保护块列表）",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "session_id": { "type": "string" }
                    },
                    "required": ["session_id"]
                }
            }
        },
        {
            "type": "function",
            "function": {
                "name": "apply_prune",
                "description": "提交只删不改的剪辑区间，由确定性脚本生成精简阅读版并插入接续标记。严禁包含受保护块。",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "session_id": { "type": "string" },
                        "deletes": {
                            "type": "array",
                            "items": {
                                "type": "object",
                                "properties": {
                                    "start_block": { "type": "string" },
                                    "end_block": { "type": "string" },
                                    "continue_from": { "type": "string" },
                                    "reason": { "type": "string" }
                                },
                                "required": ["start_block", "end_block"]
                            }
                        }
                    },
                    "required": ["session_id", "deletes"]
                }
            }
        },
        {
            "type": "function",
            "function": {
                "name": "update_rules_and_index",
                "description": "逐条更新规则、事实与会话标题。每条事实和新增规则需要 source_ref 与原话 quote。",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "upsert_rules": {
                            "type": "array",
                            "items": {"type":"object","properties":{
                                "id":{"type":"string"}, "text":{"type":"string"}, "source_ref":{"type":"string"},
                                "quote":{"type":"string","maxLength":80}, "supersedes_rule_id":{"type":"string"}
                            }, "required":["id","text","source_ref","quote"]}
                        },
                        "retire_rules": {
                            "type":"array",
                            "items":{"type":"object","properties":{
                                "id":{"type":"string"}, "superseded_by":{"type":"string"}, "reason":{"type":"string"}
                            }, "required":["id"]}
                        },
                        "session_facts": {
                            "type":"array",
                            "items":{"type":"object","properties":{
                                "session_id":{"type":"string"},
                                "entities":{"type":"array","items":{"type":"string"}},
                                "facts":{"type":"array","items":{"type":"object","properties":{
                                    "text":{"type":"string"}, "source_ref":{"type":"string"}, "event_date":{"type":"string"},
                                    "quote":{"type":"string","maxLength":80}
                                }, "required":["text","source_ref","quote"]}}
                            }, "required":["session_id","facts"]}
                        },
                        "session_titles": {
                            "type": "array",
                            "items": {
                                "type": "object",
                                "properties": {
                                    "session_id": { "type": "string" },
                                    "title": { "type": "string" }
                                },
                                "required": ["session_id", "title"]
                            }
                        }
                    }
                }
            }
        },
        {
            "type": "function",
            "function": {
                "name": "clear_pending",
                "description": "清空已经合并进长期规则的 pending 变更 ID",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "ids": {
                            "type": "array",
                            "items": { "type": "string" }
                        }
                    },
                    "required": ["ids"]
                }
            }
        },
        {
            "type": "function",
            "function": {
                "name": "suggest_hardening",
                "description": "仅在本机记录一条“文字规则升级为硬门禁”的建议（绝不改 Git 工作区），供白天开发时写入 .tbrain/contract.toml",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "rule_id": { "type": "string" },
                        "symptom": { "type": "string" },
                        "suggested_kind": { "type": "string", "enum": ["check", "fitness"] },
                        "suggested_snippet": { "type": "string" }
                    },
                    "required": ["rule_id", "symptom", "suggested_kind"]
                }
            }
        }
    ])
}
