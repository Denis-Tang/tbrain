use crate::config::ScheduleConfig;
use anyhow::{anyhow, Result};
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::process::Command;

pub const NIGHTLY_TASK_NAME: &str = "TbrainV2NightlyDream";
pub const BOOT_TASK_NAME: &str = "TbrainV2BootDreamCatchup";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScheduleStatus {
    pub nightly_registered: bool,
    pub boot_registered: bool,
    pub detail: String,
}

#[cfg(windows)]
fn schtasks_cmd() -> Command {
    use std::os::windows::process::CommandExt;
    let mut cmd = Command::new("schtasks.exe");
    cmd.creation_flags(0x0800_0000);
    cmd
}

#[cfg(windows)]
pub fn sync_windows_schedule(exe_path: &Path, cfg: &ScheduleConfig) -> Result<ScheduleStatus> {
    if !cfg.enabled {
        let _ = delete_task(NIGHTLY_TASK_NAME);
        let _ = delete_task(BOOT_TASK_NAME);
        return Ok(ScheduleStatus {
            nightly_registered: false,
            boot_registered: false,
            detail: "已关闭并移除 Windows 定时整理任务".into(),
        });
    }

    let tr = format!("\"{}\" dream", exe_path.display());
    // Nightly daily task
    let out1 = schtasks_cmd()
        .args([
            "/Create",
            "/F",
            "/TN",
            NIGHTLY_TASK_NAME,
            "/SC",
            "DAILY",
            "/ST",
            cfg.time.trim(),
            "/TR",
            &tr,
        ])
        .output()?;
    if !out1.status.success() {
        return Err(anyhow!(
            "注册夜间定时任务失败: {}",
            String::from_utf8_lossy(&out1.stderr)
        ));
    }

    let mut boot_ok = false;
    if cfg.run_on_boot {
        let out2 = schtasks_cmd()
            .args([
                "/Create",
                "/F",
                "/TN",
                BOOT_TASK_NAME,
                "/SC",
                "ONLOGON",
                "/TR",
                &tr,
            ])
            .output()?;
        boot_ok = out2.status.success();
    } else {
        let _ = delete_task(BOOT_TASK_NAME);
    }

    Ok(ScheduleStatus {
        nightly_registered: true,
        boot_registered: boot_ok,
        detail: format!(
            "已注册每晚 {} 自动 Dreaming{}",
            cfg.time,
            if boot_ok { "（含登录自动补跑）" } else { "" }
        ),
    })
}

#[cfg(windows)]
pub fn query_windows_schedule() -> ScheduleStatus {
    let nightly = task_exists(NIGHTLY_TASK_NAME);
    let boot = task_exists(BOOT_TASK_NAME);
    let detail = if nightly {
        if boot {
            "已启用夜间定时 + 登录补跑".into()
        } else {
            "已启用夜间定时".into()
        }
    } else {
        "未注册定时任务".into()
    };
    ScheduleStatus {
        nightly_registered: nightly,
        boot_registered: boot,
        detail,
    }
}

#[cfg(windows)]
fn task_exists(name: &str) -> bool {
    schtasks_cmd()
        .args(["/Query", "/TN", name])
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

#[cfg(windows)]
fn delete_task(name: &str) -> Result<()> {
    let _ = schtasks_cmd()
        .args(["/Delete", "/F", "/TN", name])
        .output()?;
    Ok(())
}

#[cfg(not(windows))]
pub fn sync_windows_schedule(_exe_path: &Path, _cfg: &ScheduleConfig) -> Result<ScheduleStatus> {
    Ok(ScheduleStatus {
        nightly_registered: false,
        boot_registered: false,
        detail: "非 Windows 环境".into(),
    })
}

#[cfg(not(windows))]
pub fn query_windows_schedule() -> ScheduleStatus {
    ScheduleStatus {
        nightly_registered: false,
        boot_registered: false,
        detail: "非 Windows 环境".into(),
    }
}
