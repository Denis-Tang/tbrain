//! Git worktree facts read straight from files, so hooks never spawn `git`.
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Worktree {
    /// Top directory of the working tree that contains the queried path.
    pub top: PathBuf,
    /// Repository directory shared by all worktrees of one repository.
    pub common_dir: PathBuf,
    /// Checked-out branch, or the commit id when HEAD is detached.
    pub head: Option<String>,
}

/// Renders a canonical path the way users type it (`D:\repo`, not `\\?\D:\repo`).
pub fn display_path(path: &Path) -> String {
    let text = path.display().to_string();
    match text.strip_prefix(r"\\?\") {
        Some(rest) if !rest.starts_with("UNC\\") => rest.to_string(),
        _ => text,
    }
}

/// Finds the worktree containing `path`. Every returned path is canonical.
pub fn worktree_of(path: &Path) -> Option<Worktree> {
    let mut dir = path.canonicalize().ok()?;
    loop {
        let dot_git = dir.join(".git");
        if let Ok(meta) = fs::metadata(&dot_git) {
            let git_dir = if meta.is_dir() {
                dot_git
            } else {
                let raw = fs::read_to_string(&dot_git).ok()?;
                let target = raw.trim().strip_prefix("gitdir:")?.trim();
                dir.join(target).canonicalize().ok()?
            };
            let common_dir = match fs::read_to_string(git_dir.join("commondir")) {
                Ok(rel) => git_dir.join(rel.trim()).canonicalize().ok()?,
                Err(_) => git_dir.clone(),
            };
            let head = fs::read_to_string(git_dir.join("HEAD")).ok().map(|raw| {
                let raw = raw.trim();
                raw.strip_prefix("ref: refs/heads/").unwrap_or(raw).to_string()
            });
            return Some(Worktree { top: dir, common_dir, head });
        }
        if !dir.pop() {
            return None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn linked_worktree_shares_the_main_repository_directory() {
        let tmp = tempfile::tempdir().unwrap();
        let main = tmp.path().join("repo");
        let git = main.join(".git");
        fs::create_dir_all(git.join("worktrees").join("wt")).unwrap();
        fs::write(git.join("HEAD"), "ref: refs/heads/main\n").unwrap();
        let linked = tmp.path().join("repo-wt");
        fs::create_dir_all(linked.join("src")).unwrap();
        let admin = git.join("worktrees").join("wt");
        fs::write(linked.join(".git"), format!("gitdir: {}\n", admin.display())).unwrap();
        fs::write(admin.join("commondir"), "../..\n").unwrap();
        fs::write(admin.join("HEAD"), "ref: refs/heads/feat/x\n").unwrap();

        let a = worktree_of(&main).unwrap();
        let b = worktree_of(&linked.join("src")).unwrap();
        assert_eq!(a.common_dir, b.common_dir);
        assert_eq!(a.top, main.canonicalize().unwrap());
        assert_eq!(b.top, linked.canonicalize().unwrap());
        assert_eq!(a.head.as_deref(), Some("main"));
        assert_eq!(b.head.as_deref(), Some("feat/x"));
        let outside = tmp.path().canonicalize().unwrap();
        assert!(worktree_of(&outside).is_none_or(|w| !w.top.starts_with(&outside)));
    }
}
