use muda::{CheckMenuItem, Menu, MenuItem, PredefinedMenuItem};
use tray_icon::{TrayIcon, TrayIconBuilder};

use super::Command;
use super::{icon, service};
use hidpp_client::{Problem, Status};
use std::path::Path;

/// Holds references to menu items that get updated dynamically.
pub struct TrayState {
    permission: Option<Problem>,
    tray: TrayIcon,
    device_item: MenuItem,
    battery_item: MenuItem,
    dpi_item: MenuItem,
    last_action_item: MenuItem,
    start_at_login_item: CheckMenuItem,
    reconnect_item: MenuItem,
    edit_config_item: MenuItem,
    quit_item: MenuItem,
    icon_connected: tray_icon::Icon,
    icon_disconnected: tray_icon::Icon,
}

pub fn build(menu: &Menu) -> anyhow::Result<TrayState> {
    let icon_connected = icon::connected()?;
    let icon_disconnected = icon::disconnected()?;

    // Info section.
    let device_item = MenuItem::new("No device", false, None);
    let battery_item = MenuItem::new("Battery: --", false, None);
    let dpi_item = MenuItem::new("DPI: --", false, None);

    menu.append(&device_item)?;
    menu.append(&battery_item)?;
    menu.append(&dpi_item)?;
    menu.append(&PredefinedMenuItem::separator())?;

    // Last action.
    let last_action_item = MenuItem::new("Last: --", false, None);
    menu.append(&last_action_item)?;
    menu.append(&PredefinedMenuItem::separator())?;

    // Actions.
    let edit_config_item = MenuItem::new("Edit Config...", true, None);
    let reconnect_item = MenuItem::new("Reconnect", true, None);
    menu.append(&edit_config_item)?;
    menu.append(&reconnect_item)?;
    menu.append(&PredefinedMenuItem::separator())?;

    // Start at login + quit.
    let start_at_login_item = CheckMenuItem::new(
        "Show Menu at Login",
        cfg!(unix),
        service::is_installed(),
        None,
    );
    let quit_item = MenuItem::new("Quit Menu Bar", true, None);
    menu.append(&start_at_login_item)?;
    menu.append(&quit_item)?;

    let tray = TrayIconBuilder::new()
        .with_icon(icon_disconnected.clone())
        .with_icon_as_template(true)
        .with_menu(Box::new(menu.clone()))
        .with_title("--")
        .with_tooltip("HID++")
        .build()?;

    Ok(TrayState {
        permission: None,
        tray,
        device_item,
        battery_item,
        dpi_item,
        last_action_item,
        start_at_login_item,
        reconnect_item,
        edit_config_item,
        quit_item,
        icon_connected,
        icon_disconnected,
    })
}

impl TrayState {
    pub fn update(&mut self, status: Option<&Status>) {
        let active = status.and_then(|s| s.active.as_ref());
        let problem = status.and_then(|s| s.problem);
        let message = match problem {
            Some(Problem::Config) => "Config error",
            Some(Problem::NoDevice) => "No device found",
            Some(Problem::Timeout) => "Device not responding",
            Some(Problem::Connection) => "Connection failed",
            Some(Problem::InputMonitoring) => "Grant Input Monitoring in Settings →",
            Some(Problem::Accessibility) => "Grant Accessibility in Settings →",
            None if status.is_none() => "Service unavailable",
            None => active.map_or("Searching...", |d| d.name.as_str()),
        };
        self.permission =
            problem.filter(|p| matches!(p, Problem::InputMonitoring | Problem::Accessibility));
        self.device_item
            .set_enabled(cfg!(target_os = "macos") && self.permission.is_some());
        self.device_item.set_text(message);
        self.edit_config_item.set_enabled(status.is_some());
        self.reconnect_item.set_text(if status.is_none() {
            "Connect to Service"
        } else {
            "Reconnect"
        });
        let battery = active
            .and_then(|d| d.battery_pct)
            .map_or_else(|| "--".to_owned(), |n| format!("{n}%"));
        let charging = if active.and_then(|d| d.charging) == Some(true) {
            " ⚡"
        } else {
            ""
        };
        self.tray.set_title(Some(&battery));
        self.battery_item
            .set_text(format!("Battery: {battery}{charging}"));
        let dpi = active
            .and_then(|d| d.dpi)
            .map_or_else(|| "--".to_owned(), |n| n.to_string());
        self.dpi_item.set_text(format!("DPI: {dpi}"));
        self.last_action_item.set_text(format!(
            "Last: {}",
            status
                .and_then(|s| s.last_action.as_deref())
                .unwrap_or("--")
        ));
        let icon = if active.is_some() {
            &self.icon_connected
        } else {
            &self.icon_disconnected
        };
        let _ = self.tray.set_icon(Some(icon.clone()));
    }

    pub fn on_menu(&self, id: &muda::MenuId, path: Option<&Path>) -> Option<Command> {
        if id == self.quit_item.id() {
            return Some(Command::Quit);
        }
        if id == self.reconnect_item.id() {
            return Some(Command::Reconnect);
        }
        if id == self.edit_config_item.id() {
            let path = path?;
            #[cfg(target_os = "macos")]
            let editor = "open";
            #[cfg(target_os = "linux")]
            let editor = "xdg-open";
            #[cfg(windows)]
            let editor = "notepad.exe";
            if let Err(err) = std::process::Command::new(editor).arg(path).spawn() {
                tracing::warn!(%err, "could not open config");
            }
        } else if id == self.device_item.id() {
            #[cfg(target_os = "macos")]
            if let Some(problem) = self.permission {
                let pane = if problem == Problem::InputMonitoring {
                    "ListenEvent"
                } else {
                    "Accessibility"
                };
                let url = format!(
                    "x-apple.systempreferences:com.apple.preference.security?Privacy_{pane}"
                );
                let _ = std::process::Command::new("open").arg(url).spawn();
            }
        } else if id == self.start_at_login_item.id() {
            let result = if service::is_installed() {
                service::uninstall()
            } else {
                service::register_login_item()
            };
            if let Err(err) = result {
                tracing::warn!(%err, "could not change login item");
            }
            self.start_at_login_item
                .set_checked(service::is_installed());
        }
        None
    }
}
