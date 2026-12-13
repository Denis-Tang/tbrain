use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

pub const DEFAULT_MEMORY_ROOT: &str = r"D:\TbrainMemory";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TbrainConfig {
    #[serde(default = "default_memory_root")]
    pub memory_root: PathBuf,
    #[serde(default)]
    pub projects: Vec<ProjectConfig>,
    #[serde(default)]
    pub llm: LlmConfig,
    #[serde(default)]
    pub dream_schedule: ScheduleConfig,
    #[serde(default)]
    pub role_policy: RolePolicy,
}

fn default_memory_root() -> PathBuf {
    PathBuf::from(DEFAULT_MEMORY_ROOT)
}

impl Default for TbrainConfig {
    fn default() -> Self {
        Self {
            memory_root: default_memory_root(),
            projects: Vec::new(),
            llm: LlmConfig::default(),
            dream_schedule: ScheduleConfig::default(),
            role_policy: RolePolicy::default(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProjectConfig {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub paths: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LlmConfig {
    #[serde(default = "default_base_url")]
    pub base_url: String,
    #[serde(default)]
    pub api_key: String,
    #[serde(default = "default_model")]
    pub model: String,
    #[serde(default = "default_timeout_secs")]
    pub timeout_secs: u64,
}

fn default_base_url() -> String {
    "http://127.0.0.1:4000/v1".to_string()
}

fn default_model() -> String {
    "deepseek-v4.1-flash".to_string()
}

fn default_timeout_secs() -> u64 {
    90
}

impl Default for LlmConfig {
    fn default() -> Self {
        Self {
            base_url: default_base_url(),
            api_key: String::new(),
            model: default_model(),
            timeout_secs: default_timeout_secs(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScheduleConfig {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_schedule_time")]
    pub time: String,
    #[serde(default = "default_true")]
    pub run_on_boot: bool,
    #[serde(default = "default_grace_mins")]
    pub active_session_grace_mins: u64,
}

fn default_true() -> bool {
    true
}

fn default_schedule_time() -> String {
    "23:30".to_string()
}

fn default_grace_mins() -> u64 {
    15
}

impl Default for ScheduleConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            time: default_schedule_time(),
            run_on_boot: true,
            active_session_grace_mins: default_grace_mins(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RolePolicy {
    #[serde(default = "default_true")]
    pub ignore_subprocesses: bool,
    /// Subagents see the project's constraints (they never write memory).
    #[serde(default = "default_true")]
    pub worker_read_rules: bool,
}

impl Default for RolePolicy {
    fn default() -> Self {
        Self {
            ignore_subprocesses: true,
            worker_read_rules: true,
        }
    }
}

pub fn app_home() -> PathBuf {
    if let Ok(home) = std::env::var("TBRAIN_HOME") {
        if !home.trim().is_empty() {
            return PathBuf::from(home.trim());
        }
    }
    let user_home = std::env::var("USERPROFILE")
        .or_else(|_| std::env::var("HOME"))
        .unwrap_or_else(|_| ".".to_string());
    PathBuf::from(user_home).join(".tbrain")
}

pub fn config_path() -> PathBuf {
    app_home().join("config.json")
}

pub fn load_config() -> Result<TbrainConfig> {
    load_config_from(&config_path())
}

pub fn load_config_from(path: &Path) -> Result<TbrainConfig> {
    if !path.exists() {
        return Ok(TbrainConfig::default());
    }
    let raw = fs::read_to_string(path)
        .with_context(|| format!("读取配置文件失败: {}", path.display()))?;
    let trimmed = raw.trim_start_matches('\u{feff}');
    if trimmed.trim().is_empty() {
        return Ok(TbrainConfig::default());
    }
    let cfg: TbrainConfig = serde_json::from_str(trimmed)
        .with_context(|| format!("解析配置文件失败: {}", path.display()))?;
    Ok(cfg)
}

pub fn save_config(cfg: &TbrainConfig) -> Result<()> {
    save_config_to(&config_path(), cfg)
}

pub fn save_config_to(path: &Path, cfg: &TbrainConfig) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let json = serde_json::to_string_pretty(cfg)?;
    atomic_write(path, json.as_bytes())
}

pub fn atomic_write(path: &Path, data: &[u8]) -> Result<()> {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)?;
    let tmp_name = format!(
        ".{}.{}.tmp",
        path.file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("tbrain"),
        uuid::Uuid::new_v4().simple()
    );
    let tmp_path = parent.join(tmp_name);
    fs::write(&tmp_path, data)?;

    // Retry rename briefly on Windows in case an editor/indexer holds a transient handle.
    let mut last_err = None;
    for attempt in 0..6 {
        match fs::rename(&tmp_path, path) {
            Ok(()) => return Ok(()),
            Err(e) => {
                // On Windows, fs::rename may fail if target exists; fall back to replace.
                if path.exists() {
                    if let Ok(()) = fs::remove_file(path) {
                        if fs::rename(&tmp_path, path).is_ok() {
                            return Ok(());
                        }
                    }
                }
                last_err = Some(e);
                std::thread::sleep(std::time::Duration::from_millis(25 * (attempt + 1)));
            }
        }
    }
    let _ = fs::remove_file(&tmp_path);
    Err(anyhow::anyhow!(
        "原子写入文件失败 {}: {:?}",
        path.display(),
        last_err
    ))
}

pub fn normalize_path_key(raw: &str) -> String {
    let replaced = raw.trim().replace('/', "\\");
    let trimmed = replaced.trim_end_matches('\\');
    trimmed.to_lowercase()
}

pub fn slugify_project_id(name: &str) -> String {
    let mut out = String::new();
    let mut last_dash = false;
    for ch in name.trim().chars() {
        if ch.is_ascii_alphanumeric() || ('\u{4e00}'..='\u{9fff}').contains(&ch) {
            out.push(ch.to_ascii_lowercase());
            last_dash = false;
        } else if !last_dash && !out.is_empty() {
            out.push('-');
            last_dash = true;
        }
    }
    let trimmed = out.trim_matches('-').to_string();
    if trimmed.is_empty() {
        format!("proj-{}", &uuid::Uuid::new_v4().simple().to_string()[..8])
    } else {
        trimmed
    }
}

impl TbrainConfig {
    pub fn resolve_project_for_cwd(&self, cwd: &str) -> Option<&ProjectConfig> {
        let target = normalize_path_key(cwd);
        if target.is_empty() {
            return None;
        }
        let mut best: Option<(&ProjectConfig, usize)> = None;
        for proj in &self.projects {
            for p in &proj.paths {
                let key = normalize_path_key(p);
                if key.is_empty() {
                    continue;
                }
                let matched = target == key
                    || (target.len() > key.len()
                        && target.starts_with(&key)
                        && target.as_bytes()[key.len()] == b'\\');
                if matched {
                    match best {
                        Some((_, len)) if len >= key.len() => {}
                        _ => best = Some((proj, key.len())),
                    }
                }
            }
        }
        best.map(|(p, _)| p).or_else(|| self.project_sharing_repository(cwd))
    }

    /// A worktree of a registered repository belongs to that project wherever it lives.
    /// Only a path registered as a worktree's top directory claims its repository, so
    /// registering a subfolder never pulls in the rest of a larger repository.
    fn project_sharing_repository(&self, cwd: &str) -> Option<&ProjectConfig> {
        let here = crate::gitinfo::worktree_of(Path::new(cwd.trim()))?;
        let mut same_repo = None;
        for proj in &self.projects {
            for p in &proj.paths {
                let path = Path::new(p.trim());
                let Some(w) = crate::gitinfo::worktree_of(path) else { continue };
                if w.common_dir != here.common_dir || !path.canonicalize().is_ok_and(|p| p == w.top) {
                    continue;
                }
                // A project registered for this very worktree wins over its siblings.
                if w.top == here.top {
                    return Some(proj);
                }
                same_repo.get_or_insert(proj);
            }
        }
        same_repo
    }

    pub fn project_memory_dir(&self, project_id: &str) -> PathBuf {
        self.memory_root.join(project_id)
    }

    pub fn upsert_project(&mut self, name: String, paths: Vec<String>) -> ProjectConfig {
        let clean_paths: Vec<String> = paths
            .into_iter()
            .map(|p| p.trim().to_string())
            .filter(|p| !p.is_empty())
            .collect();
        if let Some(existing) = self
            .projects
            .iter_mut()
            .find(|p| p.name.eq_ignore_ascii_case(&name) || p.id == slugify_project_id(&name))
        {
            existing.name = name;
            for path in clean_paths {
                let k = normalize_path_key(&path);
                if !existing
                    .paths
                    .iter()
                    .any(|e| normalize_path_key(e) == k)
                {
                    existing.paths.push(path);
                }
            }
            return existing.clone();
        }
        let proj = ProjectConfig {
            id: slugify_project_id(&name),
            name,
            paths: clean_paths,
        };
        self.projects.push(proj.clone());
        proj
    }

    pub fn remove_project(&mut self, id_or_name: &str) -> bool {
        let before = self.projects.len();
        self.projects
            .retain(|p| p.id != id_or_name && !p.name.eq_ignore_ascii_case(id_or_name));
        self.projects.len() != before
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_longest_matching_project_path() {
        let mut cfg = TbrainConfig::default();
        cfg.upsert_project("Root".into(), vec![r"D:\Work".into()]);
        cfg.upsert_project("Sub".into(), vec![r"D:\Work\Tbrain".into()]);

        let found = cfg
            .resolve_project_for_cwd(r"D:\Work\Tbrain\crates\tbrain-core")
            .unwrap();
        assert_eq!(found.name, "Sub");

        let found_root = cfg.resolve_project_for_cwd(r"D:\Work\Other").unwrap();
        assert_eq!(found_root.name, "Root");

        assert!(cfg.resolve_project_for_cwd(r"D:\Work2\Foo").is_none());
    }

    fn fake_repo(root: &Path, name: &str) -> PathBuf {
        let repo = root.join(name);
        std::fs::create_dir_all(repo.join(".git").join("worktrees")).unwrap();
        std::fs::write(repo.join(".git").join("HEAD"), "ref: refs/heads/main\n").unwrap();
        repo
    }

    fn fake_worktree(root: &Path, repo: &Path, name: &str) -> PathBuf {
        let admin = repo.join(".git").join("worktrees").join(name);
        std::fs::create_dir_all(&admin).unwrap();
        std::fs::write(admin.join("commondir"), "../..\n").unwrap();
        std::fs::write(admin.join("HEAD"), format!("ref: refs/heads/{name}\n")).unwrap();
        let dir = root.join(name);
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::write(dir.join(".git"), format!("gitdir: {}\n", admin.display())).unwrap();
        dir
    }

    // MEMORY_RULES S14, S15
    #[test]
    fn linked_worktrees_of_a_registered_repository_resolve_to_its_project() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let repo = fake_repo(&root, "app");
        let sibling = fake_worktree(&root, &repo, "app-v2");
        let other = fake_repo(&root, "other");
        let other_wt = fake_worktree(&root, &other, "other-wt");
        let mut cfg = TbrainConfig::default();
        cfg.upsert_project("App".into(), vec![repo.display().to_string()]);
        // A registered subfolder must not claim the rest of its repository.
        cfg.upsert_project("Docs".into(), vec![other.join("docs").display().to_string()]);
        std::fs::create_dir_all(other.join("docs")).unwrap();

        let found = cfg.resolve_project_for_cwd(&sibling.join("src").display().to_string());
        assert_eq!(found.map(|p| p.name.as_str()), Some("App"));
        assert!(cfg.resolve_project_for_cwd(&other_wt.display().to_string()).is_none());
        assert!(cfg.resolve_project_for_cwd(&root.join("app-v3").display().to_string()).is_none());
    }
}
