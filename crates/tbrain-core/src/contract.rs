use crate::config::atomic_write;
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

pub const CONTRACT_REL_PATH: &str = ".tbrain/contract.toml";

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RepoContract {
    #[serde(default)]
    pub project: Option<String>,
    #[serde(default)]
    pub checks: Vec<CheckSpec>,
    #[serde(default)]
    pub fitness: Vec<FitnessSpec>,
    #[serde(default)]
    pub features: Vec<FeatureSpec>,
    #[serde(default)]
    pub rules: Vec<ContractRule>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CheckSpec {
    pub id: String,
    pub name: String,
    pub command: String,
    #[serde(default = "default_true")]
    pub required: bool,
    #[serde(default = "default_timeout")]
    pub timeout_secs: u64,
    #[serde(default)]
    pub scope_paths: Vec<String>,
    #[serde(default)]
    pub max_duration_ms: Option<u64>,
    #[serde(default)]
    pub rule_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FitnessSpec {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub include_paths: Vec<String>,
    #[serde(default)]
    pub exclude_paths: Vec<String>,
    #[serde(default)]
    pub extensions: Vec<String>,
    #[serde(default)]
    pub forbid_patterns: Vec<String>,
    #[serde(default)]
    pub max_occurrences: usize,
    #[serde(default)]
    pub fix_hint: String,
    #[serde(default)]
    pub rule_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FeatureSpec {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub paths: Vec<String>,
    #[serde(default)]
    pub checks: Vec<String>,
    #[serde(default)]
    pub artifact_hint: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ContractRule {
    pub id: String,
    pub text: String,
    #[serde(default)]
    pub check_id: Option<String>,
    #[serde(default)]
    pub fitness_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GitSnapshot {
    pub is_git: bool,
    pub branch: String,
    pub head_sha: String,
    pub dirty: bool,
    pub changed_files: Vec<String>,
    pub touched_gate_files: Vec<String>,
}

impl Default for GitSnapshot {
    fn default() -> Self {
        Self {
            is_git: false,
            branch: "non-git".into(),
            head_sha: "N/A".into(),
            dirty: false,
            changed_files: Vec::new(),
            touched_gate_files: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FitnessHit {
    pub file: String,
    pub line: usize,
    pub pattern: String,
    pub snippet: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FitnessOutcome {
    pub id: String,
    pub name: String,
    pub passed: bool,
    pub occurrences: usize,
    pub limit: usize,
    pub ratcheted_limit: Option<usize>,
    pub fix_hint: String,
    pub hits: Vec<FitnessHit>,
}

fn default_true() -> bool {
    true
}

fn default_timeout() -> u64 {
    120
}

pub fn contract_path(repo_dir: &Path) -> PathBuf {
    repo_dir.join(".tbrain").join("contract.toml")
}

pub fn load_contract(repo_dir: &Path) -> Result<Option<(RepoContract, String)>> {
    let p = contract_path(repo_dir);
    if !p.exists() {
        return Ok(None);
    }
    let raw = fs::read_to_string(&p)
        .with_context(|| format!("读取仓库契约失败: {}", p.display()))?;
    let trimmed = raw.trim_start_matches('\u{feff}');
    let contract: RepoContract = toml::from_str(trimmed)
        .with_context(|| format!("解析 {} 失败", p.display()))?;
    let hash = simple_hash(trimmed);
    Ok(Some((contract, hash)))
}

pub fn write_default_contract(repo_dir: &Path, project_name: &str) -> Result<PathBuf> {
    let p = contract_path(repo_dir);
    if p.exists() {
        return Ok(p);
    }
    let template = format!(
        r##"# Tbrain V2.1 仓库确定性契约（随 Git 分支与提交演进）
project = "{project_name}"

# 1. 必跑硬门禁（复用项目已有测试/构建/检查命令）
# [[checks]]
# id = "unit-tests"
# name = "核心单元测试"
# command = "cargo test"
# required = true
# timeout_secs = 120
# scope_paths = ["src/"]

# 2. 结构防长歪扫描（毫秒级静态扫描，封杀跨层引用与反模式）
# [[fitness]]
# id = "no-skip-tests"
# name = "禁止跳过测试的逃生通道"
# include_paths = ["src/", "tests/"]
# extensions = ["rs", "ts", "js", "py"]
# forbid_patterns = ["#[ignore]", "test.skip(", "pytest.mark.skip"]
# max_occurrences = 0
# fix_hint = "请修复根因，不要跳过失败的测试。"

# 3. 用户视角功能地图（共享词汇表：大白话功能 -> 代码路径 -> 验收命令）
# [[features]]
# id = "core-flow"
# name = "核心主流程"
# paths = ["src/"]
# checks = ["unit-tests"]
"##
    );
    atomic_write(&p, template.as_bytes())?;
    Ok(p)
}

pub fn inspect_git_state(repo_dir: &Path) -> GitSnapshot {
    let run = |args: &[&str]| -> Option<String> {
        let mut cmd = Command::new("git");
        cmd.arg("-C").arg(repo_dir).args(args);
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x0800_0000);
        }
        let out = cmd.output().ok()?;
        if !out.status.success() {
            return None;
        }
        Some(String::from_utf8_lossy(&out.stdout).trim().to_string())
    };

    let Some(head_sha) = run(&["rev-parse", "--short=8", "HEAD"]) else {
        return GitSnapshot::default();
    };

    let branch = run(&["branch", "--show-current"])
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "detached".into());

    let mut changed_set = BTreeSet::new();
    if let Some(porcelain) = run(&["-c", "core.quotepath=false", "status", "--porcelain"]) {
        for line in porcelain.lines() {
            if line.len() >= 4 {
                let raw_path = line[3..].trim();
                let path = raw_path
                    .split(" -> ")
                    .last()
                    .unwrap_or(raw_path)
                    .trim_matches('"')
                    .replace('\\', "/");
                if !path.is_empty() {
                    changed_set.insert(path);
                }
            }
        }
    }

    let changed_files: Vec<String> = changed_set.into_iter().collect();
    let dirty = !changed_files.is_empty();
    let touched_gate_files: Vec<String> = changed_files
        .iter()
        .filter(|p| is_gate_sensitive_path(p))
        .cloned()
        .collect();

    GitSnapshot {
        is_git: true,
        branch,
        head_sha,
        dirty,
        changed_files,
        touched_gate_files,
    }
}

pub fn is_gate_sensitive_path(path: &str) -> bool {
    let lower = path.replace('\\', "/").to_ascii_lowercase();
    lower == ".tbrain/contract.toml"
        || lower.starts_with(".tbrain/")
        || lower.starts_with("tests/")
        || lower.contains("/tests/")
        || lower.contains("_test.")
        || lower.contains(".test.")
        || lower.contains(".spec.")
        || lower.starts_with("scripts/verify")
}

/// Fast pure-Rust architectural fitness scanner (millisecond repo scan, zero external tools).
pub fn run_fitness_scan(
    repo_dir: &Path,
    spec: &FitnessSpec,
    ratcheted_limit: Option<usize>,
) -> FitnessOutcome {
    let effective_limit = match ratcheted_limit {
        Some(r) => r.min(spec.max_occurrences),
        None => spec.max_occurrences,
    };

    let mut files_to_scan = Vec::new();
    let roots: Vec<PathBuf> = if spec.include_paths.is_empty() {
        vec![repo_dir.to_path_buf()]
    } else {
        spec.include_paths
            .iter()
            .map(|p| repo_dir.join(p))
            .collect()
    };

    for root in roots {
        collect_files(repo_dir, &root, &spec.exclude_paths, &spec.extensions, &mut files_to_scan);
    }

    let mut hits = Vec::new();
    for abs_path in files_to_scan {
        let Ok(content) = fs::read_to_string(&abs_path) else {
            continue;
        };
        let rel = abs_path
            .strip_prefix(repo_dir)
            .unwrap_or(&abs_path)
            .to_string_lossy()
            .replace('\\', "/");

        for (idx, line) in content.lines().enumerate() {
            for pat in &spec.forbid_patterns {
                if !pat.is_empty() && line.contains(pat.as_str()) {
                    hits.push(FitnessHit {
                        file: rel.clone(),
                        line: idx + 1,
                        pattern: pat.clone(),
                        snippet: line.trim().chars().take(120).collect(),
                    });
                }
            }
        }
    }

    let occurrences = hits.len();
    let passed = occurrences <= effective_limit;
    // Keep at most 15 hits in the artifact for concise reporting
    hits.truncate(15);

    FitnessOutcome {
        id: spec.id.clone(),
        name: spec.name.clone(),
        passed,
        occurrences,
        limit: spec.max_occurrences,
        ratcheted_limit,
        fix_hint: spec.fix_hint.clone(),
        hits,
    }
}

fn collect_files(
    repo_dir: &Path,
    cur: &Path,
    exclude_paths: &[String],
    extensions: &[String],
    out: &mut Vec<PathBuf>,
) {
    if !cur.exists() {
        return;
    }
    if cur.is_file() {
        if should_include_file(repo_dir, cur, exclude_paths, extensions) {
            out.push(cur.to_path_buf());
        }
        return;
    }
    let Ok(rd) = fs::read_dir(cur) else {
        return;
    };
    for entry in rd.flatten() {
        let p = entry.path();
        let name = entry.file_name().to_string_lossy().to_string();
        if matches!(
            name.as_str(),
            ".git" | "target" | "node_modules" | ".venv" | "dist" | "build" | "__pycache__"
        ) {
            continue;
        }
        let rel = p
            .strip_prefix(repo_dir)
            .unwrap_or(&p)
            .to_string_lossy()
            .replace('\\', "/");
        if exclude_paths
            .iter()
            .any(|ex| rel.starts_with(ex.trim_start_matches("./")))
        {
            continue;
        }
        if p.is_dir() {
            collect_files(repo_dir, &p, exclude_paths, extensions, out);
        } else if should_include_file(repo_dir, &p, exclude_paths, extensions) {
            out.push(p);
        }
    }
}

fn should_include_file(
    repo_dir: &Path,
    file: &Path,
    exclude_paths: &[String],
    extensions: &[String],
) -> bool {
    let rel = file
        .strip_prefix(repo_dir)
        .unwrap_or(file)
        .to_string_lossy()
        .replace('\\', "/");
    if exclude_paths
        .iter()
        .any(|ex| rel.starts_with(ex.trim_start_matches("./")))
    {
        return false;
    }
    if extensions.is_empty() {
        return true;
    }
    let ext = file
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    extensions
        .iter()
        .any(|want| want.trim_start_matches('.').eq_ignore_ascii_case(&ext))
}

pub fn path_matches_any(path: &str, prefixes: &[String]) -> bool {
    let p = path.replace('\\', "/").to_ascii_lowercase();
    prefixes.iter().any(|pref| {
        let clean = pref
            .replace('\\', "/")
            .trim_start_matches("./")
            .to_ascii_lowercase();
        !clean.is_empty() && (p == clean || p.starts_with(&clean))
    })
}

pub fn simple_hash(text: &str) -> String {
    // Deterministic FNV-1a 64-bit hex hash (zero extra crate needed)
    let mut hash: u64 = 0xcbf29ce484222325;
    for byte in text.as_bytes() {
        hash ^= *byte as u64;
        hash = hash.wrapping_mul(0x100000001b3);
    }
    format!("{:016x}", hash)
}
