use crate::config::{atomic_write, ProjectConfig, TbrainConfig};
use crate::contract::{
    inspect_git_state, load_contract, path_matches_any, run_fitness_scan, CheckSpec,
    FitnessOutcome, GitSnapshot,
};
use crate::storage::ProjectStore;
use anyhow::{anyhow, Result};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Instant;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RatchetState {
    pub min_required_checks: usize,
    pub min_fitness_rules: usize,
    pub min_features: usize,
    #[serde(default)]
    pub max_fitness_hits: HashMap<String, usize>,
    #[serde(default)]
    pub approved_contract_hash: Option<String>,
    #[serde(default)]
    pub updated_at: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CheckOutcome {
    pub id: String,
    pub name: String,
    pub command: String,
    pub required: bool,
    pub status: String, // "passed" | "failed" | "env_error" | "duration_exceeded"
    pub exit_code: Option<i32>,
    pub duration_ms: u64,
    pub max_duration_ms: Option<u64>,
    pub output_tail: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VerificationArtifact {
    pub project_id: String,
    pub project_name: String,
    pub repo_dir: String,
    pub timestamp: String,
    pub passed: bool,
    pub git: GitSnapshot,
    pub contract_present: bool,
    pub contract_hash: Option<String>,
    pub gate_tamper_warning: bool,
    pub ratchet_status: String, // "upgraded" | "steady" | "violated" | "no_contract"
    pub ratchet_violations: Vec<String>,
    pub impacted_features: Vec<String>,
    pub checks: Vec<CheckOutcome>,
    pub fitness: Vec<FitnessOutcome>,
    pub total_duration_ms: u64,
    pub artifact_path: String,
}

pub fn ratchet_path(store: &ProjectStore) -> PathBuf {
    store.root.join("state").join("ratchet.json")
}

pub fn latest_verify_path(store: &ProjectStore) -> PathBuf {
    store.root.join("artifacts").join("latest-verify.json")
}

pub fn load_ratchet(store: &ProjectStore) -> RatchetState {
    let p = ratchet_path(store);
    if !p.exists() {
        return RatchetState::default();
    }
    fs::read_to_string(&p)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

pub fn save_ratchet(store: &ProjectStore, r: &RatchetState) -> Result<()> {
    let json = serde_json::to_string_pretty(r)?;
    atomic_write(&ratchet_path(store), json.as_bytes())
}

pub fn load_latest_verify(store: &ProjectStore) -> Option<VerificationArtifact> {
    let p = latest_verify_path(store);
    if !p.exists() {
        return None;
    }
    fs::read_to_string(&p)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
}

/// Human approval in Desktop Workbench or CLI: resets ratchet floor to current contract
/// when the user intentionally removes/relaxes a gate.
pub fn approve_ratchet(cfg: &TbrainConfig, project_id: &str, repo_override: Option<&Path>) -> Result<RatchetState> {
    let (proj, repo_dir) = resolve_project_and_repo(cfg, project_id, repo_override)?;
    let store = ProjectStore::new(&cfg.memory_root, &proj.id, &proj.name);
    let _guard = store.lock()?;
    store.ensure_initialized()?;

    let Some((contract, hash)) = load_contract(&repo_dir)? else {
        return Err(anyhow!("当前仓库未找到 .tbrain/contract.toml"));
    };

    let req_checks = contract.checks.iter().filter(|c| c.required).count();
    let mut max_hits = HashMap::new();
    for f in &contract.fitness {
        let outcome = run_fitness_scan(&repo_dir, f, None);
        max_hits.insert(f.id.clone(), outcome.occurrences.min(f.max_occurrences));
    }

    let next = RatchetState {
        min_required_checks: req_checks,
        min_fitness_rules: contract.fitness.len(),
        min_features: contract.features.len(),
        max_fitness_hits: max_hits,
        approved_contract_hash: Some(hash),
        updated_at: Some(Utc::now().to_rfc3339()),
    };
    save_ratchet(&store, &next)?;
    Ok(next)
}

pub fn resolve_project_and_repo<'a>(
    cfg: &'a TbrainConfig,
    project_id: &str,
    repo_override: Option<&Path>,
) -> Result<(&'a ProjectConfig, PathBuf)> {
    let proj = cfg
        .projects
        .iter()
        .find(|p| p.id == project_id || p.name.eq_ignore_ascii_case(project_id))
        .ok_or_else(|| anyhow!("未找到项目: {}", project_id))?;

    let repo_dir = match repo_override {
        Some(p) => p.to_path_buf(),
        None => proj
            .paths
            .first()
            .map(PathBuf::from)
            .ok_or_else(|| anyhow!("项目 {} 未配置仓库路径", proj.name))?,
    };
    Ok((proj, repo_dir))
}

/// Core deterministic verification engine:
/// 1. Reads Git state & detects gate/test tampering.
/// 2. Enforces monotonic Ratchet Floor (stored outside repo).
/// 3. Runs pure-Rust Architectural Fitness scanner.
/// 4. Runs all required contract check commands (captures exit code, duration, output).
/// 5. Auto-ratchets upward on clean pass & writes Verification Artifact.
pub fn run_verify(
    cfg: &TbrainConfig,
    project_id: &str,
    repo_override: Option<&Path>,
) -> Result<VerificationArtifact> {
    let started = Instant::now();
    let (proj, repo_dir) = resolve_project_and_repo(cfg, project_id, repo_override)?;
    let store = ProjectStore::new(&cfg.memory_root, &proj.id, &proj.name);
    let _guard = store.lock()?;
    store.ensure_initialized()?;
    fs::create_dir_all(store.root.join("artifacts"))?;

    let git = inspect_git_state(&repo_dir);
    let gate_tamper_warning = !git.touched_gate_files.is_empty();
    let now = Utc::now();

    let Some((contract, contract_hash)) = load_contract(&repo_dir)? else {
        let artifact = VerificationArtifact {
            project_id: proj.id.clone(),
            project_name: proj.name.clone(),
            repo_dir: repo_dir.display().to_string(),
            timestamp: now.to_rfc3339(),
            passed: true,
            git,
            contract_present: false,
            contract_hash: None,
            gate_tamper_warning,
            ratchet_status: "no_contract".into(),
            ratchet_violations: Vec::new(),
            impacted_features: Vec::new(),
            checks: Vec::new(),
            fitness: Vec::new(),
            total_duration_ms: started.elapsed().as_millis() as u64,
            artifact_path: String::new(),
        };
        return persist_artifact(&store, artifact);
    };

    let mut ratchet = load_ratchet(&store);
    let mut ratchet_violations = Vec::new();
    let req_checks_count = contract.checks.iter().filter(|c| c.required).count();

    // Enforce monotonic Ratchet Floor (unless user explicitly approved this exact contract hash)
    let is_approved_hash = ratchet
        .approved_contract_hash
        .as_deref()
        .map(|h| h == contract_hash)
        .unwrap_or(false);

    if !is_approved_hash {
        if req_checks_count < ratchet.min_required_checks {
            ratchet_violations.push(format!(
                "棘轮拦截：必跑硬门禁数从 {} 条降到了 {} 条（如需故意删减，请由用户在工作台或执行 `tbrain ratchet approve` 批准）",
                ratchet.min_required_checks, req_checks_count
            ));
        }
        if contract.fitness.len() < ratchet.min_fitness_rules {
            ratchet_violations.push(format!(
                "棘轮拦截：结构防长歪规则数从 {} 条降到了 {} 条（禁止擅自删除结构守卫）",
                ratchet.min_fitness_rules,
                contract.fitness.len()
            ));
        }
        if contract.features.len() < ratchet.min_features {
            ratchet_violations.push(format!(
                "棘轮拦截：功能地图条目数从 {} 条降到了 {} 条",
                ratchet.min_features,
                contract.features.len()
            ));
        }
    }

    // Impacted features from current git diff
    let impacted_features: Vec<String> = contract
        .features
        .iter()
        .filter(|f| {
            git.changed_files
                .iter()
                .any(|cf| path_matches_any(cf, &f.paths))
        })
        .map(|f| format!("{} ({})", f.name, f.id))
        .collect();

    // 1. Run Architectural Fitness scans (millisecond pure-Rust scan)
    let mut fitness_outcomes = Vec::new();
    let mut all_fitness_passed = true;
    for f in &contract.fitness {
        let floor = if is_approved_hash {
            None
        } else {
            ratchet.max_fitness_hits.get(&f.id).copied()
        };
        let outcome = run_fitness_scan(&repo_dir, f, floor);
        if !outcome.passed {
            all_fitness_passed = false;
        }
        fitness_outcomes.push(outcome);
    }

    // 2. Run all required checks (and optional checks whose scope matches current diff)
    let mut check_outcomes = Vec::new();
    let mut all_checks_passed = true;
    for c in &contract.checks {
        let should_run = c.required
            || c.scope_paths.is_empty()
            || git
                .changed_files
                .iter()
                .any(|cf| path_matches_any(cf, &c.scope_paths));
        if !should_run {
            continue;
        }
        let outcome = execute_check(&repo_dir, c);
        if c.required && outcome.status != "passed" {
            all_checks_passed = false;
        }
        check_outcomes.push(outcome);
    }

    let passed = ratchet_violations.is_empty() && all_fitness_passed && all_checks_passed;

    // 3. Auto-upgrade Ratchet Floor monotonically when everything passes!
    let ratchet_status = if !ratchet_violations.is_empty() {
        "violated".to_string()
    } else if passed {
        let mut upgraded = false;
        if req_checks_count > ratchet.min_required_checks {
            ratchet.min_required_checks = req_checks_count;
            upgraded = true;
        }
        if contract.fitness.len() > ratchet.min_fitness_rules {
            ratchet.min_fitness_rules = contract.fitness.len();
            upgraded = true;
        }
        if contract.features.len() > ratchet.min_features {
            ratchet.min_features = contract.features.len();
            upgraded = true;
        }
        for fo in &fitness_outcomes {
            let prev = ratchet.max_fitness_hits.get(&fo.id).copied();
            if prev.map(|p| fo.occurrences < p).unwrap_or(true) {
                ratchet.max_fitness_hits.insert(fo.id.clone(), fo.occurrences);
                if prev.is_some() {
                    upgraded = true;
                }
            }
        }
        ratchet.updated_at = Some(now.to_rfc3339());
        let _ = save_ratchet(&store, &ratchet);
        if upgraded {
            "upgraded".to_string()
        } else {
            "steady".to_string()
        }
    } else {
        "steady".to_string()
    };

    let artifact = VerificationArtifact {
        project_id: proj.id.clone(),
        project_name: proj.name.clone(),
        repo_dir: repo_dir.display().to_string(),
        timestamp: now.to_rfc3339(),
        passed,
        git,
        contract_present: true,
        contract_hash: Some(contract_hash),
        gate_tamper_warning,
        ratchet_status,
        ratchet_violations,
        impacted_features,
        checks: check_outcomes,
        fitness: fitness_outcomes,
        total_duration_ms: started.elapsed().as_millis() as u64,
        artifact_path: String::new(),
    };

    persist_artifact(&store, artifact)
}

fn execute_check(repo_dir: &Path, spec: &CheckSpec) -> CheckOutcome {
    let t0 = Instant::now();
    #[cfg(windows)]
    let output_res = {
        use std::os::windows::process::CommandExt;
        let run_shell = |exe: &str| {
            Command::new(exe)
                .args(["-NoProfile", "-Command", &spec.command])
                .current_dir(repo_dir)
                .creation_flags(0x0800_0000)
                .output()
        };
        match run_shell("pwsh") {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => run_shell("powershell"),
            other => other,
        }
    };

    #[cfg(not(windows))]
    let output_res = Command::new("sh")
        .args(["-c", &spec.command])
        .current_dir(repo_dir)
        .output();

    let duration_ms = t0.elapsed().as_millis() as u64;
    match output_res {
        Ok(out) => {
            let mut combined = String::from_utf8_lossy(&out.stdout).to_string();
            let err_str = String::from_utf8_lossy(&out.stderr);
            if !err_str.trim().is_empty() {
                if !combined.is_empty() {
                    combined.push('\n');
                }
                combined.push_str(&err_str);
            }
            let tail: String = combined
                .lines()
                .rev()
                .take(16)
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .collect::<Vec<_>>()
                .join("\n");

            let exit_code = out.status.code();
            let status = if !out.status.success() {
                "failed"
            } else if let Some(limit) = spec.max_duration_ms {
                if duration_ms > limit {
                    "duration_exceeded"
                } else {
                    "passed"
                }
            } else {
                "passed"
            };

            CheckOutcome {
                id: spec.id.clone(),
                name: spec.name.clone(),
                command: spec.command.clone(),
                required: spec.required,
                status: status.to_string(),
                exit_code,
                duration_ms,
                max_duration_ms: spec.max_duration_ms,
                output_tail: tail,
            }
        }
        Err(e) => CheckOutcome {
            id: spec.id.clone(),
            name: spec.name.clone(),
            command: spec.command.clone(),
            required: spec.required,
            status: "env_error".to_string(),
            exit_code: None,
            duration_ms,
            max_duration_ms: spec.max_duration_ms,
            output_tail: format!("无法启动检查命令: {}", e),
        },
    }
}

fn persist_artifact(
    store: &ProjectStore,
    mut artifact: VerificationArtifact,
) -> Result<VerificationArtifact> {
    let stamp = Utc::now().format("%Y-%m-%d_%H%M%S");
    let sha = artifact.git.head_sha.replace('/', "_");
    let base = format!("{}_{}", stamp, sha);
    let md_path = store.root.join("artifacts").join(format!("{}.md", base));
    artifact.artifact_path = md_path.display().to_string();

    let json_bytes = serde_json::to_string_pretty(&artifact)?;
    atomic_write(
        &store.root.join("artifacts").join(format!("{}.json", base)),
        json_bytes.as_bytes(),
    )?;
    atomic_write(&latest_verify_path(store), json_bytes.as_bytes())?;
    atomic_write(&md_path, render_artifact_markdown(&artifact).as_bytes())?;
    Ok(artifact)
}

fn render_artifact_markdown(a: &VerificationArtifact) -> String {
    let mut out = String::new();
    let badge = if a.passed { "PASS ✅" } else { "FAIL ❌" };
    out.push_str(&format!("# {} · 验货证据单 ({})\n\n", a.project_name, badge));
    out.push_str(&format!(
        "- 时间: `{}`\n- Git: `{} @ {}` ({})\n- 棘轮状态: `{}`\n- 总耗时: `{} ms`\n\n",
        a.timestamp,
        a.git.branch,
        a.git.head_sha,
        if a.git.dirty { "工作区有未提交改动" } else { "工作区干净" },
        a.ratchet_status,
        a.total_duration_ms
    ));

    if a.gate_tamper_warning {
        out.push_str("> ⚠️ **门禁变更告警**：本次改动触及了契约/测试文件，请负责人重点核对是否放宽了门禁：\n");
        for f in &a.git.touched_gate_files {
            out.push_str(&format!("> - `{}`\n", f));
        }
        out.push('\n');
    }

    if !a.ratchet_violations.is_empty() {
        out.push_str("## 棘轮拦截\n\n");
        for v in &a.ratchet_violations {
            out.push_str(&format!("- {}\n", v));
        }
        out.push('\n');
    }

    if !a.impacted_features.is_empty() {
        out.push_str("## 本次改动涉及的用户功能\n\n");
        for f in &a.impacted_features {
            out.push_str(&format!("- {}\n", f));
        }
        out.push('\n');
    }

    out.push_str("## 行为门禁检查\n\n");
    if a.checks.is_empty() {
        out.push_str("（无）\n\n");
    } else {
        for c in &a.checks {
            out.push_str(&format!(
                "- [{}] **{}** (`{}`) · {} ms\n",
                c.status.to_uppercase(),
                c.name,
                c.id,
                c.duration_ms
            ));
        }
        out.push('\n');
    }

    out.push_str("## 结构防长歪扫描\n\n");
    if a.fitness.is_empty() {
        out.push_str("（无）\n");
    } else {
        for f in &a.fitness {
            let st = if f.passed { "PASS" } else { "FAIL" };
            out.push_str(&format!(
                "- [{}] **{}** (`{}`) · 命中 {} 处（上限 {}）\n",
                st, f.name, f.id, f.occurrences, f.limit
            ));
            for h in f.hits.iter().take(5) {
                out.push_str(&format!("  - `{}:{}` `{}`\n", h.file, h.line, h.snippet));
            }
        }
    }
    out
}

/// Optional Scheme-A Git pre-commit hook installer / clean remover.
pub fn install_git_pre_commit(repo_dir: &Path, exe_path: &Path, project_id: &str) -> Result<PathBuf> {
    let hooks_dir = repo_dir.join(".git").join("hooks");
    if !hooks_dir.exists() {
        return Err(anyhow!("未找到 Git hooks 目录: {}", hooks_dir.display()));
    }
    let hook_path = hooks_dir.join("pre-commit");
    let existing = if hook_path.exists() {
        strip_tbrain_pre_commit(&fs::read_to_string(&hook_path)?)
    } else {
        "#!/bin/sh\n".to_string()
    };
    let exe = exe_path.display().to_string().replace('\\', "/");
    let block = format!(
        "# >>> tbrain-v2-pre-commit >>>\n\"{}\" verify --project \"{}\" || exit 1\n# <<< tbrain-v2-pre-commit <<<\n",
        exe, project_id
    );
    let combined = format!("{}\n{}", existing.trim_end(), block);
    atomic_write(&hook_path, combined.as_bytes())?;
    Ok(hook_path)
}

pub fn remove_git_pre_commit(repo_dir: &Path) -> Result<bool> {
    let hook_path = repo_dir.join(".git").join("hooks").join("pre-commit");
    if !hook_path.exists() {
        return Ok(false);
    }
    let raw = fs::read_to_string(&hook_path)?;
    let cleaned = strip_tbrain_pre_commit(&raw);
    if cleaned == raw {
        return Ok(false);
    }
    if cleaned.trim() == "#!/bin/sh" || cleaned.trim().is_empty() {
        fs::remove_file(&hook_path)?;
    } else {
        atomic_write(&hook_path, cleaned.as_bytes())?;
    }
    Ok(true)
}

fn strip_tbrain_pre_commit(raw: &str) -> String {
    let mut out = Vec::new();
    let mut skip = false;
    for line in raw.lines() {
        if line.trim() == "# >>> tbrain-v2-pre-commit >>>" {
            skip = true;
            continue;
        }
        if line.trim() == "# <<< tbrain-v2-pre-commit <<<" {
            skip = false;
            continue;
        }
        if !skip {
            out.push(line);
        }
    }
    format!("{}\n", out.join("\n").trim_end())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ratchet_blocks_removing_required_check_and_forbids_pattern_regression() {
        let tmp = tempfile::tempdir().unwrap();
        let mem_root = tmp.path().join("mem");
        let repo_dir = tmp.path().join("repo");
        fs::create_dir_all(repo_dir.join("src")).unwrap();
        fs::write(repo_dir.join("src").join("app.rs"), "fn main() {}\n").unwrap();

        let mut cfg = TbrainConfig::default();
        cfg.memory_root = mem_root;
        let proj = cfg.upsert_project("Demo".into(), vec![repo_dir.display().to_string()]);

        // Initial contract with 1 required check + 1 fitness rule
        let contract1 = r#"
project = "Demo"
[[checks]]
id = "ok-check"
name = "基础检查"
command = "Write-Output OK"
required = true

[[fitness]]
id = "no-bad"
name = "禁止禁用写法"
include_paths = ["src/"]
extensions = ["rs"]
forbid_patterns = ["FORBIDDEN_CALL"]
max_occurrences = 0
fix_hint = "请改用安全接口"
"#;
        atomic_write(&repo_dir.join(".tbrain").join("contract.toml"), contract1.as_bytes()).unwrap();

        let r1 = run_verify(&cfg, &proj.id, None).unwrap();
        assert!(r1.passed);
        assert_eq!(r1.ratchet_status, "upgraded");

        // Now inject forbidden pattern -> fitness MUST FAIL!
        fs::write(repo_dir.join("src").join("app.rs"), "fn main() { FORBIDDEN_CALL(); }\n").unwrap();
        let r2 = run_verify(&cfg, &proj.id, None).unwrap();
        assert!(!r2.passed);
        assert!(!r2.fitness[0].passed);

        // Fix code back, but try to sneakily delete the required check -> RATCHET MUST BLOCK!
        fs::write(repo_dir.join("src").join("app.rs"), "fn main() {}\n").unwrap();
        let contract_weakened = r#"
project = "Demo"
[[fitness]]
id = "no-bad"
name = "禁止禁用写法"
include_paths = ["src/"]
extensions = ["rs"]
forbid_patterns = ["FORBIDDEN_CALL"]
max_occurrences = 0
"#;
        atomic_write(&repo_dir.join(".tbrain").join("contract.toml"), contract_weakened.as_bytes()).unwrap();

        let r3 = run_verify(&cfg, &proj.id, None).unwrap();
        assert!(!r3.passed);
        assert_eq!(r3.ratchet_status, "violated");
        assert!(!r3.ratchet_violations.is_empty());

        // Human approves ratchet -> now passes!
        approve_ratchet(&cfg, &proj.id, None).unwrap();
        let r4 = run_verify(&cfg, &proj.id, None).unwrap();
        assert!(r4.passed);
    }
}
