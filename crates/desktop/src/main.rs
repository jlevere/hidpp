mod icon;
mod service;
mod tray;
#[cfg(target_os = "macos")]
mod wake;

use std::{path::PathBuf, process::Stdio, time::Duration};

use clap::Parser;
use futures::StreamExt;
use hidpp_client::{Client, Error, Status};
use muda::MenuEvent;
use tao::{
    event::Event,
    event_loop::{ControlFlow, EventLoopBuilder, EventLoopProxy},
};
use tokio::{io::AsyncReadExt, process, sync::mpsc};

#[derive(Parser)]
#[command(name = "hidpp-tray", version, about = "HID++ menu bar client")]
struct Options {
    /// Start the sibling hidppd when launching without a running service.
    #[arg(long)]
    start_service: bool,
}

#[derive(Debug, Clone)]
enum DesktopEvent {
    Status(Option<Status>),
    Menu(MenuEvent),
    Stopped,
}

enum Command {
    Reconnect,
    Quit,
}

struct WorkerExit(EventLoopProxy<DesktopEvent>);
impl Drop for WorkerExit {
    fn drop(&mut self) {
        let _ = self.0.send_event(DesktopEvent::Stopped);
    }
}

fn main() -> anyhow::Result<()> {
    let options = Options::parse();
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .init();
    let Some(_lock) = single_instance()? else {
        return Ok(());
    };
    #[allow(unused_mut)]
    let mut event_loop = EventLoopBuilder::<DesktopEvent>::with_user_event().build();
    #[cfg(target_os = "macos")]
    {
        use tao::platform::macos::EventLoopExtMacOS;
        event_loop.set_activation_policy(tao::platform::macos::ActivationPolicy::Accessory);
    }

    let menu_proxy = event_loop.create_proxy();
    MenuEvent::set_event_handler(Some(move |event| {
        let _ = menu_proxy.send_event(DesktopEvent::Menu(event));
    }));
    let menu = muda::Menu::new();
    let mut tray = tray::build(&menu)?;
    tray.update(None);
    let mut config_path: Option<PathBuf> = None;
    let (reload, rx) = mpsc::channel(1);
    let (signal, available) = mpsc::channel(1);
    #[cfg(target_os = "macos")]
    let _ready = {
        wake::observe(signal.clone());
        hidpp_ipc::notifications::watch_ready(signal.clone())
    };
    let proxy = event_loop.create_proxy();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    std::thread::Builder::new()
        .name("hidpp-client".into())
        .spawn(move || {
            let exit = WorkerExit(proxy);
            runtime.block_on(worker(
                &exit.0,
                rx,
                available,
                options.start_service || is_bundled(),
            ));
        })?;

    event_loop.run(move |event, _, flow| {
        *flow = ControlFlow::Wait;
        let Event::UserEvent(event) = event else {
            return;
        };
        match event {
            DesktopEvent::Status(status) => {
                config_path = status.as_ref().map(|s| s.config_path.clone());
                tray.update(status.as_ref());
            }
            DesktopEvent::Menu(event) => match tray.on_menu(&event.id, config_path.as_deref()) {
                Some(Command::Quit) => *flow = ControlFlow::Exit,
                Some(Command::Reconnect) => {
                    // A click on "Connect to Service" racing automatic recovery
                    // must never reload device settings on the new connection.
                    let command = if config_path.is_some() {
                        &reload
                    } else {
                        &signal
                    };
                    let _ = command.try_send(());
                }
                None => {}
            },
            DesktopEvent::Stopped => *flow = ControlFlow::ExitWithCode(1),
        }
    })
}

fn is_bundled() -> bool {
    cfg!(target_os = "macos")
        && std::env::current_exe().is_ok_and(|p| p.ends_with("Contents/MacOS/hidpp-tray"))
}

async fn worker(
    proxy: &EventLoopProxy<DesktopEvent>,
    mut reconnect: mpsc::Receiver<()>,
    mut available: mpsc::Receiver<()>,
    mut start: bool,
) {
    loop {
        // Only a new connection consumes these signals. A final buffered status
        // from the previous daemon can arrive after its replacement is ready.
        let _ = available.try_recv();
        match session(proxy, &mut reconnect, start).await {
            Ok(()) => return,
            Err(error) => tracing::warn!(%error, "service unavailable"),
        }
        start = false;
        if proxy.send_event(DesktopEvent::Status(None)).is_err() {
            return;
        }
        tokio::select! {
            command = reconnect.recv() => if command.is_none() { return; },
            Some(()) = available.recv() => {}
        }
    }
}

async fn session(
    proxy: &EventLoopProxy<DesktopEvent>,
    reconnect: &mut mpsc::Receiver<()>,
    start: bool,
) -> anyhow::Result<()> {
    let client = match Client::connect().await {
        Err(Error::Unavailable(_)) if start => {
            start_service().await?;
            Client::connect().await?
        }
        other => other?,
    };
    let mut updates = Client::subscribe().await?;
    loop {
        tokio::select! {
            status = updates.next() => {
                let Some(status) = status else {anyhow::bail!("hidppd disconnected")};
                if proxy.send_event(DesktopEvent::Status(Some(status?))).is_err() {return Ok(());}
            }
            command = reconnect.recv() => {
                if command.is_none() {return Ok(());}
                match client.reconnect().await {
                    Ok(()) => {}
                    Err(Error::Daemon(error)) => tracing::warn!(%error, "reload rejected"),
                    Err(error) => return Err(error.into()),
                }
            }
        }
    }
}

// The standalone app can start its bundled daemon. Its stdout carries exactly
// one readiness signal after bind. Closing the UI leaves the service running.
async fn start_service() -> anyhow::Result<()> {
    let binary =
        std::env::current_exe()?.with_file_name(format!("hidppd{}", std::env::consts::EXE_SUFFIX));
    let mut child = process::Command::new(binary)
        .arg("--notify-ready")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .spawn()?;
    let mut stdout = child
        .stdout
        .take()
        .ok_or_else(|| anyhow::anyhow!("missing service startup pipe"))?;
    tokio::spawn(async move {
        let _ = child.wait().await;
    });
    let mut message = [0; 6];
    tokio::time::timeout(Duration::from_secs(5), stdout.read_exact(&mut message)).await??;
    anyhow::ensure!(&message == b"ready\n", "invalid service startup signal");
    Ok(())
}

fn single_instance() -> std::io::Result<Option<std::fs::File>> {
    let home =
        std::env::home_dir().ok_or_else(|| std::io::Error::other("missing home directory"))?;
    let dir = home.join(".config/hidpp");
    std::fs::create_dir_all(&dir)?;
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(dir.join("tray.lock"))?;
    match file.try_lock() {
        Ok(()) => Ok(Some(file)),
        Err(std::fs::TryLockError::WouldBlock) => Ok(None),
        Err(std::fs::TryLockError::Error(e)) => Err(e),
    }
}
