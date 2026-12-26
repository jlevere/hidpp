#[cfg(unix)]
use std::path::{Path, PathBuf};
#[cfg(unix)]
use std::process::Command;

pub fn homebrew_managed() -> bool {
    #[cfg(target_os = "macos")]
    {
        std::env::var_os("HOME").is_some_and(|home| {
            Path::new(&home)
                .join("Library/LaunchAgents/homebrew.mxcl.hidpp.plist")
                .is_file()
        })
    }
    #[cfg(not(target_os = "macos"))]
    {
        false
    }
}

/// Check if the login item is currently registered.
pub fn is_installed() -> bool {
    #[cfg(target_os = "macos")]
    {
        macos::plist_path().exists()
    }
    #[cfg(target_os = "linux")]
    {
        linux::service_path().exists()
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        false
    }
}

#[cfg(target_os = "linux")]
use linux as backend;
#[cfg(target_os = "macos")]
use macos as backend;

#[cfg(unix)]
pub fn register_login_item() -> anyhow::Result<()> {
    backend::register(&std::env::current_exe()?)
}

#[cfg(unix)]
pub use backend::uninstall;

#[cfg(windows)]
pub fn register_login_item() -> anyhow::Result<()> {
    anyhow::bail!("start at login is unavailable on Windows")
}

#[cfg(windows)]
pub use register_login_item as uninstall;

// ── macOS ──────────────────────────────────────────────────

#[cfg(target_os = "macos")]
mod macos {
    use super::*;

    const PLIST_LABEL: &str = "com.jlevere.hidpp";

    pub(crate) fn plist_path() -> PathBuf {
        let home = std::env::var("HOME").unwrap_or_else(|_| ".".into());
        Path::new(&home)
            .join("Library/LaunchAgents")
            .join(format!("{PLIST_LABEL}.plist"))
    }

    fn generate_plist(exe_path: &Path) -> String {
        let home = std::env::var("HOME").unwrap_or_else(|_| ".".into());
        let log_path = Path::new(&home).join("Library/Logs/hidppd.log");
        format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>Label</key>
    <string>{PLIST_LABEL}</string>
    <key>ProgramArguments</key>
    <array>
        <string>{exe}</string>
    </array>
    <key>RunAtLoad</key>
    <true/>
    <key>KeepAlive</key>
    <dict>
        <key>SuccessfulExit</key>
        <false/>
    </dict>
    <key>ThrottleInterval</key>
    <integer>5</integer>
    <key>StandardOutPath</key>
    <string>{log}</string>
    <key>StandardErrorPath</key>
    <string>{log}</string>
</dict>
</plist>"#,
            exe = exe_path.display(),
            log = log_path.display(),
        )
    }

    /// Write the launchd plist without loading it.
    pub fn register(exe: &Path) -> anyhow::Result<()> {
        let plist = plist_path();

        if let Some(parent) = plist.parent() {
            std::fs::create_dir_all(parent)?;
        }

        std::fs::write(&plist, generate_plist(exe))?;
        Ok(())
    }

    pub fn uninstall() -> anyhow::Result<()> {
        let plist = plist_path();
        if plist.exists() {
            let _ = Command::new("launchctl")
                .args(["unload", &plist.to_string_lossy()])
                .output();
            std::fs::remove_file(&plist)?;
        }
        Ok(())
    }
}

// ── Linux ──────────────────────────────────────────────────

#[cfg(target_os = "linux")]
mod linux {
    use super::*;

    pub(crate) fn service_path() -> PathBuf {
        let home = std::env::var("HOME").unwrap_or_else(|_| ".".into());
        Path::new(&home)
            .join(".config/systemd/user")
            .join("hidppd.service")
    }

    fn generate_unit(exe_path: &Path) -> String {
        format!(
            r#"[Unit]
Description=HID++ device daemon
Documentation=https://github.com/jlevere/hidpp
After=graphical-session.target

[Service]
Type=simple
ExecStart={exe}
Restart=on-failure
RestartSec=5
Environment=RUST_LOG=info

[Install]
WantedBy=default.target"#,
            exe = exe_path.display(),
        )
    }

    pub fn register(exe: &Path) -> anyhow::Result<()> {
        let unit = service_path();
        if let Some(parent) = unit.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(&unit, generate_unit(exe))?;
        let _ = Command::new("systemctl")
            .args(["--user", "daemon-reload"])
            .output();
        let _ = Command::new("systemctl")
            .args(["--user", "enable", "hidppd.service"])
            .output();
        Ok(())
    }

    pub fn uninstall() -> anyhow::Result<()> {
        let unit = service_path();
        let _ = Command::new("systemctl")
            .args(["--user", "stop", "hidppd.service"])
            .output();
        let _ = Command::new("systemctl")
            .args(["--user", "disable", "hidppd.service"])
            .output();
        if unit.exists() {
            std::fs::remove_file(&unit)?;
            let _ = Command::new("systemctl")
                .args(["--user", "daemon-reload"])
                .output();
        }
        Ok(())
    }
}
