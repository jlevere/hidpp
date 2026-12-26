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
    menu: Menu,
    device_rows: Vec<MenuItem>,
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
    menu.append(&device_item)?;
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
        menu: menu.clone(),
        device_rows: Vec::new(),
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
        let devices = status.map_or(&[][..], |s| s.devices.as_slice());
        let problem = status.and_then(|s| s.problem);
        let message = match problem {
            Some(Problem::Config) => "Config error",
            Some(Problem::NoDevice) => "No device found",
            Some(Problem::Timeout) => "Device not responding",
            Some(Problem::Connection) => "Connection failed",
            Some(Problem::InputMonitoring) => "Grant Input Monitoring in Settings →",
            Some(Problem::Accessibility) => "Grant Accessibility in Settings →",
            None if status.is_none() => "Service unavailable",
            None => match devices {
                [] => "Searching...",
                [_] => "Connected",
                _ => "Connected devices",
            },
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
        let battery = devices
            .iter()
            .filter_map(|d| d.battery_pct)
            .min()
            .map_or_else(|| "--".to_owned(), |n| format!("{n}%"));
        self.tray.set_title(Some(&battery));
        self.update_rows(devices);
        self.last_action_item.set_text(format!(
            "Last: {}",
            status
                .and_then(|s| s.last_action.as_deref())
                .unwrap_or("--")
        ));
        let icon = if !devices.is_empty() {
            &self.icon_connected
        } else {
            &self.icon_disconnected
        };
        let _ = self.tray.set_icon(Some(icon.clone()));
    }

    fn update_rows(&mut self, devices: &[hidpp_client::DeviceInfo]) {
        for row in self
            .device_rows
            .drain(devices.len().min(self.device_rows.len())..)
        {
            if let Err(error) = self.menu.remove(&row) {
                tracing::warn!(%error, "could not remove device from menu");
            }
        }
        for (index, device) in devices.iter().enumerate() {
            let mut parts = vec![device.name.clone()];
            if let Some(pct) = device.battery_pct {
                let charging = if device.charging == Some(true) {
                    " ⚡"
                } else {
                    ""
                };
                parts.push(format!("{pct}%{charging}"));
            }
            if let Some(dpi) = device.dpi {
                parts.push(format!("{dpi} DPI"));
            }
            if device.profile_error.is_some() {
                parts.push("Profile error".to_owned());
            }
            let text = parts.join("  ·  ");
            if let Some(row) = self.device_rows.get(index) {
                row.set_text(text);
            } else {
                let row = MenuItem::new(text, false, None);
                if let Err(error) = self.menu.insert(&row, index + 1) {
                    tracing::warn!(%error, "could not add device to menu");
                    return;
                }
                self.device_rows.push(row);
            }
        }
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
