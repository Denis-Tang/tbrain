use anyhow::Result;
use serde::Serialize;
use std::path::{Path, PathBuf};

#[derive(Debug, Serialize)]
struct DoctorReport {
    current_exe: PathBuf,
    path_exe: Option<PathBuf>,
    matches: Option<bool>,
    warning: Option<String>,
}

pub fn doctor(json: bool) -> Result<()> {
    let current_exe = std::env::current_exe()?;
    let path = std::env::var_os("PATH").unwrap_or_default();
    let extensions = if cfg!(windows) {
        std::env::var("PATHEXT").unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD".into())
    } else {
        String::new()
    };
    let path_exe = find_path_tbrain(std::env::split_paths(&path), &extensions);
    let matches = path_exe
        .as_ref()
        .map(|candidate| comparable_path(candidate) == comparable_path(&current_exe));
    let warning = path_exe.as_ref().filter(|_| matches == Some(false)).map(|candidate| {
        format!(
            "PATH 上的 tbrain 指向 {}，注入命令已使用绝对路径；如需在终端直接用 tbrain，请调整 PATH 或移除旧版本",
            candidate.display()
        )
    });
    let report = DoctorReport {
        current_exe,
        path_exe,
        matches,
        warning,
    };
    if json {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        println!("当前程序: {}", report.current_exe.display());
        if let Some(path) = &report.path_exe {
            println!("PATH 首个命中: {}", path.display());
        } else {
            println!("PATH 上未找到 tbrain");
        }
        if let Some(warning) = &report.warning {
            println!("警告: {warning}");
        }
    }
    Ok(())
}

fn find_path_tbrain(paths: impl IntoIterator<Item = PathBuf>, extensions: &str) -> Option<PathBuf> {
    for dir in paths {
        for ext in extensions.split(';').map(str::trim) {
            let candidate = dir.join(format!("tbrain{ext}"));
            if is_executable(&candidate) {
                return std::path::absolute(candidate).ok();
            }
        }
    }
    None
}

fn is_executable(path: &Path) -> bool {
    let Ok(meta) = path.metadata() else {
        return false;
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.is_file() && meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        meta.is_file()
    }
}

fn comparable_path(path: &Path) -> String {
    let resolved = path.canonicalize().or_else(|_| std::path::absolute(path));
    let path = resolved.as_deref().unwrap_or(path);
    path.to_string_lossy().replace('\\', "/").to_lowercase()
}
