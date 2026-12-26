use muda::{CheckMenuItem, Menu, MenuItem, PredefinedMenuItem};
use tray_icon::{TrayIcon, TrayIconBuilder};

use super::{icon, service};
use hidpp_daemon::{DaemonCommand, DaemonEvent, Problem};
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
    let start_at_login_item = if service::homebrew_managed() {
        CheckMenuItem::new("Start at Login (Homebrew)", false, true, None)
    } else {
        CheckMenuItem::new("Start at Login", cfg!(unix), service::is_installed(), None)
    };
    let quit_item = MenuItem::new("Quit", true, None);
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
    pub fn update(&mut self, status: &DaemonEvent) {
        match status {
            DaemonEvent::Connected {
                name,
                battery_pct,
                dpi,
            } => {
                self.device_item.set_text(name);
                self.device_item.set_enabled(false);
                self.permission = None;
                self.reconnect_item.set_text("Reconnect");
                if let Some(pct) = battery_pct {
                    self.battery_item.set_text(format!("Battery: {pct}%"));
                    self.tray.set_title(Some(&format!("{pct}%")));
                } else {
                    self.battery_item.set_text("Battery: --");
                    self.tray.set_title(Some(""));
                }
                if let Some(d) = dpi {
                    self.dpi_item.set_text(format!("DPI: {d}"));
                }
                let _ = self.tray.set_icon(Some(self.icon_connected.clone()));
            }
            DaemonEvent::Disconnected | DaemonEvent::Reconnecting => {
                self.device_item.set_text("Searching...");
                self.device_item.set_enabled(false);
                self.permission = None;
                self.reconnect_item.set_text("Reconnect");
                self.battery_item.set_text("Battery: --");
                self.dpi_item.set_text("DPI: --");
                self.tray.set_title(Some("--"));
                let _ = self.tray.set_icon(Some(self.icon_disconnected.clone()));
            }
            DaemonEvent::BatteryUpdate {
                percentage,
                charging,
            } => {
                let status = if *charging { " ⚡" } else { "" };
                self.battery_item
                    .set_text(format!("Battery: {percentage}%{status}"));
                self.tray.set_title(Some(&format!("{percentage}%")));
            }
            DaemonEvent::ActionExecuted { description } => {
                self.last_action_item
                    .set_text(format!("Last: {description}"));
            }
            DaemonEvent::Error(problem) => {
                let message = match problem {
                    Problem::Config => "Config error",
                    Problem::NoDevice => "No device found",
                    Problem::Timeout => "Device not responding",
                    Problem::Connection => "Connection failed",
                    Problem::InputMonitoring => "Grant Input Monitoring in Settings",
                    Problem::Accessibility => "Grant Accessibility in Settings",
                };
                self.permission = match problem {
                    Problem::InputMonitoring | Problem::Accessibility => Some(*problem),
                    _ => None,
                };
                self.device_item.set_enabled(self.permission.is_some());
                if self.permission.is_some() {
                    self.device_item.set_text(format!("{message} →"));
                } else {
                    self.device_item.set_text(format!("Error: {message}"));
                }
                if *problem == Problem::InputMonitoring {
                    self.reconnect_item.set_text("Restart to apply permissions");
                }
            }
        }
    }

    pub fn on_menu(&self, id: &muda::MenuId, path: &Path) -> Option<DaemonCommand> {
        if id == self.quit_item.id() {
            return Some(DaemonCommand::Shutdown);
        }
        if id == self.reconnect_item.id() {
            // IOKit caches Input Monitoring for the lifetime of the process.
            return Some(if self.permission == Some(Problem::InputMonitoring) {
                DaemonCommand::Shutdown
            } else {
                DaemonCommand::Reconnect
            });
        }
        if id == self.edit_config_item.id() {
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
        } else if id == self.start_at_login_item.id() && !service::homebrew_managed() {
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
