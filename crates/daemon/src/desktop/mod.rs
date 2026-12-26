mod icon;
mod service;
mod tray;

use std::path::PathBuf;

use hidpp::DeviceIndex;
use hidpp_daemon::{DaemonCommand, DaemonEvent, config};
use muda::MenuEvent;
use tao::event::Event;
use tao::event_loop::{ControlFlow, EventLoopBuilder, EventLoopProxy};
use tracing::{info, warn};

#[derive(Debug, Clone)]
enum DesktopEvent {
    Status(DaemonEvent),
    Menu(MenuEvent),
    Stopped { failed: bool },
}

// Wake the desktop even when the worker unwinds. Otherwise the menu
// would keep running with no device session or command receiver.
struct WorkerExit(EventLoopProxy<DesktopEvent>);

impl Drop for WorkerExit {
    fn drop(&mut self) {
        let _ = self.0.send_event(DesktopEvent::Stopped {
            failed: std::thread::panicking(),
        });
    }
}

pub fn run(config_path: Option<PathBuf>, device_index: Option<DeviceIndex>) -> anyhow::Result<()> {
    // Single instance enforcement.
    let _lock = match single_instance_lock() {
        Ok(lock) => lock,
        Err(msg) => {
            eprintln!("{msg}");
            // On macOS, show a dialog so the user knows why nothing happened.
            #[cfg(target_os = "macos")]
            {
                let _ = std::process::Command::new("osascript")
                    .arg("-e")
                    .arg(r#"display dialog "HID++ is already running." buttons {"OK"} default button "OK" with icon caution"#)
                    .output();
            }
            std::process::exit(0);
        }
    };

    // Create config on first launch if needed.
    let cfg_path = config_path.unwrap_or_else(config::default_config_path);
    let first_launch = config::create_default(&cfg_path)?;

    // Create tao event loop.
    #[allow(unused_mut)] // mut needed on macOS for set_activation_policy
    let mut event_loop = EventLoopBuilder::<DesktopEvent>::with_user_event().build();

    // Hide dock icon.
    #[cfg(target_os = "macos")]
    {
        use tao::platform::macos::EventLoopExtMacOS;
        event_loop.set_activation_policy(tao::platform::macos::ActivationPolicy::Accessory);
    }

    let proxy = event_loop.create_proxy();
    let menu_proxy = event_loop.create_proxy();
    MenuEvent::set_event_handler(Some(move |event| {
        let _ = menu_proxy.send_event(DesktopEvent::Menu(event));
    }));

    // Command channel: tray UI → background daemon.
    let (cmd_tx, cmd_rx) = tokio::sync::watch::channel(DaemonCommand::Reconnect);

    // Build the menu bar.
    let menu = muda::Menu::new();
    let mut tray = tray::build(&menu)?;

    // First-launch notification — name the actual config file so the user
    // knows where to look. The "Edit Config..." tray item opens this path.
    if first_launch {
        #[cfg(target_os = "macos")]
        {
            let msg = format!("Edit {} to map buttons and gestures.", cfg_path.display());
            let _ = std::process::Command::new("osascript")
                .arg("-e")
                .arg("on run argv")
                .arg("-e")
                .arg(r#"display notification (item 1 of argv) with title "HID++""#)
                .arg("-e")
                .arg("end run")
                .arg("--")
                .arg(msg)
                .spawn();
        }
    }

    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let daemon_config = cfg_path.clone();
    let control = cmd_tx.clone();
    std::thread::Builder::new()
        .name("hidppd".into())
        .spawn(move || {
            let exit = WorkerExit(proxy);
            let runtime = rt;
            let publish = |status| {
                let _ = exit.0.send_event(DesktopEvent::Status(status));
            };
            runtime.block_on(async {
                tokio::select! {
                    result = hidpp_daemon::run(&daemon_config, device_index, control, cmd_rx, publish) => if let Err(e) = result { tracing::error!(%e,"daemon stopped"); },
                    result = shutdown_signal() => {
                        if let Err(error) = result {
                            warn!("shutdown signal handler failed: {error}");
                        }
                    }
                }
            });
        })?;

    info!("HID++ running");

    // Main event loop.
    event_loop.run(move |event, _, control_flow| {
        *control_flow = ControlFlow::Wait;

        let Event::UserEvent(event) = event else {
            return;
        };
        match event {
            DesktopEvent::Stopped { failed } => {
                *control_flow = ControlFlow::ExitWithCode(i32::from(failed))
            }
            DesktopEvent::Status(status) => tray.update(&status),
            DesktopEvent::Menu(event) => {
                if let Some(command) = tray.on_menu(&event.id, &cfg_path) {
                    cmd_tx.send_if_modified(|current| {
                        if *current == DaemonCommand::Shutdown {
                            return false;
                        }
                        *current = command;
                        true
                    });
                }
            }
        }
    });
}

pub(crate) async fn shutdown_signal() -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        let mut terminate = signal(SignalKind::terminate())?;
        tokio::select! {
            _ = terminate.recv() => Ok(()),
            result = tokio::signal::ctrl_c() => result,
        }
    }
    #[cfg(not(unix))]
    tokio::signal::ctrl_c().await
}

fn single_instance_lock() -> Result<std::fs::File, String> {
    let file = std::fs::OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(std::env::temp_dir().join("hidpp-daemon.lock"))
        .map_err(|e| format!("lockfile open failed: {e}"))?;
    file.try_lock().map_err(|e| match e {
        std::fs::TryLockError::WouldBlock => "HID++ is already running.".to_owned(),
        std::fs::TryLockError::Error(e) => format!("lock failed: {e}"),
    })?;
    Ok(file)
}
