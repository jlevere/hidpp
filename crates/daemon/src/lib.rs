mod action;
mod bridge;
pub mod config;
mod discovery;
mod gesture;
mod listen;
mod mappings;
mod operations;
#[cfg(target_os = "macos")]
mod platform;
mod server;
mod session;
mod settings;

use std::path::Path;

use hidpp::DeviceIndex;
use hidpp_device::DeviceError;
use hidpp_transport::TransportError;
use tokio::sync::mpsc;
use tracing::warn;

use bridge::{DaemonEvent, Problem};
use config::Profiles;
pub use listen::run_listen_only;

struct Controls {
    commands: mpsc::Receiver<Box<Profiles>>,
    wake: mpsc::Receiver<()>,
}

#[derive(Debug)]
enum Trigger {
    Shutdown,
    Reconnect(Box<Profiles>),
    Wake,
}

impl Controls {
    async fn next(&mut self, accept_wake: bool) -> Trigger {
        tokio::select! {
            biased;
            command = self.commands.recv() => command.map_or(Trigger::Shutdown, Trigger::Reconnect),
            Some(()) = self.wake.recv(), if accept_wake => Trigger::Wake,
        }
    }

    async fn supervise(&mut self, devices: impl Future<Output = ()>) -> Trigger {
        tokio::select! {
            biased;
            trigger = self.next(true) => trigger,
            () = devices => self.next(true).await,
        }
    }
}

pub async fn run(
    path: &Path,
    index: Option<DeviceIndex>,
    ready: impl FnOnce() -> std::io::Result<()>,
) -> std::io::Result<()> {
    let listener = hidpp_ipc::transport::Listener::bind()?;
    let (control, commands) = mpsc::channel(1);
    let server = server::Server::new(&std::path::absolute(path)?, control);
    ready()?;
    #[cfg(target_os = "macos")]
    hidpp_ipc::notifications::announce_ready();
    tokio::select! {
        result = server.listen(listener) => result,
        () = supervise(path,index,commands,&server) => Ok(()),
    }
}

async fn supervise(
    path: &Path,
    index: Option<DeviceIndex>,
    commands: mpsc::Receiver<Box<Profiles>>,
    server: &server::Server,
) {
    let (power, wake) = mpsc::channel(1);
    #[cfg(target_os = "macos")]
    let _power = hidpp_ipc::notifications::watch_power(power);
    #[cfg(not(target_os = "macos"))]
    drop(power);
    let mut controls = Controls { commands, wake };
    let mut runtime = session::Runtime::default();
    let mut profiles = match config::read(path) {
        Ok(profiles) => Some(Box::new(profiles)),
        Err(err) => {
            warn!(%err, "failed to load configuration");
            server.config_error(true);
            None
        }
    };
    loop {
        let trigger = match &profiles {
            Some(cfg) => {
                server.idle(None);
                controls
                    .supervise(discovery::run(cfg, index, &runtime, server))
                    .await
            }
            None => controls.next(false).await,
        };
        match trigger {
            Trigger::Shutdown => return,
            Trigger::Reconnect(next) => {
                runtime.input.get_mut().permissions_changed();
                profiles = Some(next);
            }
            Trigger::Wake => {}
        }
    }
}

fn classify_error(e: &DeviceError) -> Problem {
    match e {
        DeviceError::Transport(TransportError::DeviceNotFound) => Problem::NoDevice,
        DeviceError::PingFailed | DeviceError::Transport(TransportError::Timeout) => {
            Problem::Timeout
        }
        #[cfg(target_os = "macos")]
        DeviceError::Transport(TransportError::Io(_))
            if objc2_io_kit::IOHIDCheckAccess(objc2_io_kit::IOHIDRequestType::ListenEvent)
                == objc2_io_kit::IOHIDAccessType::Denied =>
        {
            Problem::InputMonitoring
        }
        _ => Problem::Connection,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::future::pending;

    #[tokio::test]
    async fn shutdown_cancels_setup_even_if_the_watcher_stopped() {
        let (tx, commands) = mpsc::channel(1);
        let (_, wake) = mpsc::channel(1);
        let mut controls = Controls { commands, wake };
        let setup = async {
            drop(tx);
            pending().await
        };
        assert!(matches!(controls.supervise(setup).await, Trigger::Shutdown));
    }

    #[tokio::test]
    async fn reconnect_interrupts_active_session_without_another_wake() {
        let (tx, commands) = mpsc::channel(1);
        let (_watcher, wake) = mpsc::channel(1);
        let mut controls = Controls { commands, wake };
        let session = async {
            assert!(tx.try_send(Box::default()).is_ok());
            pending().await
        };
        assert!(matches!(
            controls.supervise(session).await,
            Trigger::Reconnect(_)
        ));
    }

    #[tokio::test]
    async fn stopped_discovery_can_still_wake() {
        let (_tx, commands) = mpsc::channel(1);
        let (watcher, wake) = mpsc::channel(1);
        let mut controls = Controls { commands, wake };
        let session = async {
            assert!(watcher.try_send(()).is_ok());
        };
        assert!(matches!(controls.supervise(session).await, Trigger::Wake));
    }

    #[tokio::test]
    async fn broken_config_ignores_system_wake() {
        let (tx, commands) = mpsc::channel(1);
        let (watcher, wake) = mpsc::channel(1);
        assert!(watcher.try_send(()).is_ok());
        let mut controls = Controls { commands, wake };
        let ready = tokio::select! {
            biased;
            _ = controls.next(false) => true,
            () = std::future::ready(()) => false,
        };
        assert!(!ready);
        assert!(tx.try_send(Box::default()).is_ok());
        assert!(matches!(controls.next(false).await, Trigger::Reconnect(_)));
        assert!(matches!(controls.next(true).await, Trigger::Wake));
    }
}
