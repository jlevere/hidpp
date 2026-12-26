mod action;
mod bridge;
pub mod config;
mod gesture;
mod listen;
mod operations;
#[cfg(target_os = "macos")]
mod platform;
mod server;
mod session;

use std::path::Path;

use hidpp::DeviceIndex;
use hidpp_device::DeviceError;
use hidpp_transport::{TransportError, native::watch_arrivals};
use tokio::sync::{mpsc, watch};
use tracing::warn;

use bridge::{DaemonCommand, DaemonEvent, Problem};
pub use listen::run_listen_only;

struct Controls {
    commands: watch::Receiver<DaemonCommand>,
    wake: mpsc::Receiver<()>,
}

#[derive(Debug, PartialEq, Eq)]
enum Trigger {
    Shutdown,
    Reconnect,
    Wake,
}

impl Controls {
    async fn next(&mut self, accept_wake: bool) -> Trigger {
        tokio::select! {
            biased;
            change = self.commands.changed() => {
                if change.is_err() || *self.commands.borrow_and_update() == DaemonCommand::Shutdown {
                    Trigger::Shutdown
                } else {
                    Trigger::Reconnect
                }
            }
            Some(()) = self.wake.recv(), if accept_wake => Trigger::Wake,
        }
    }

    async fn supervise(
        &mut self,
        session: impl Future<Output = Result<(), DeviceError>>,
        emit: &dyn Fn(Problem),
    ) -> Trigger {
        // Dropping the session cancels discovery and releases its HID reader.
        // End its scope before parking for the next arrival.
        let result = tokio::select! {
            biased;
            trigger = self.next(true) => return trigger,
            result = session => result,
        };
        match result {
            Ok(()) => emit(Problem::NoDevice),
            Err(err) => {
                warn!(%err, "device session failed");
                emit(classify_error(&err));
            }
        }
        self.next(true).await
    }
}

pub async fn run(
    path: &Path,
    index: Option<DeviceIndex>,
    ready: impl FnOnce() -> std::io::Result<()>,
) -> std::io::Result<()> {
    let listener = hidpp_ipc::transport::Listener::bind()?;
    let (control, commands) = watch::channel(DaemonCommand::Reconnect);
    let server = server::Server::new(&std::path::absolute(path)?, control);
    let emit = |problem| server.idle(Some(problem));
    ready()?;
    tokio::select! {
        result = server.listen(listener) => result,
        () = supervise(path,index,commands,&emit,&server) => Ok(()),
    }
}

async fn supervise(
    path: &Path,
    index: Option<DeviceIndex>,
    commands: watch::Receiver<DaemonCommand>,
    emit: &dyn Fn(Problem),
    server: &server::Server,
) {
    let (tx, wake) = mpsc::channel(1);
    #[cfg(target_os = "macos")]
    let _power = platform::watch_power(tx.clone());
    if let Err(err) = watch_arrivals(tx) {
        warn!(%err, "HID arrival notifications unavailable");
    }
    let mut controls = Controls { commands, wake };
    let mut input = action::Input::default();
    loop {
        let trigger = match config::load(path) {
            Ok(cfg) => {
                server.idle(None);
                controls
                    .supervise(session::run(&cfg, index, &mut input, server), emit)
                    .await
            }
            Err(err) => {
                warn!(%err, "failed to load configuration");
                emit(Problem::Config);
                controls.next(false).await
            }
        };
        match trigger {
            Trigger::Shutdown => return,
            Trigger::Reconnect => input.permissions_changed(),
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
        let (tx, commands) = watch::channel(DaemonCommand::Reconnect);
        let (_, wake) = mpsc::channel(1);
        let mut controls = Controls { commands, wake };
        let setup = async {
            tx.send_replace(DaemonCommand::Shutdown);
            pending().await
        };
        assert_eq!(controls.supervise(setup, &|_| {}).await, Trigger::Shutdown);
    }

    #[tokio::test]
    async fn reconnect_interrupts_active_session_without_another_wake() {
        let (tx, commands) = watch::channel(DaemonCommand::Reconnect);
        let (_watcher, wake) = mpsc::channel(1);
        let mut controls = Controls { commands, wake };
        let session = async {
            tx.send_replace(DaemonCommand::Reconnect);
            pending().await
        };
        assert_eq!(
            controls.supervise(session, &|_| {}).await,
            Trigger::Reconnect
        );
    }

    #[tokio::test]
    async fn failed_connection_waits_for_a_real_arrival() {
        let (_tx, commands) = watch::channel(DaemonCommand::Reconnect);
        let (watcher, wake) = mpsc::channel(1);
        let mut controls = Controls { commands, wake };
        let emit = |event| {
            assert!(matches!(event, Problem::Timeout));
            assert!(watcher.try_send(()).is_ok());
        };
        let session = async { Err(DeviceError::PingFailed) };
        assert_eq!(controls.supervise(session, &emit).await, Trigger::Wake);
    }

    #[tokio::test]
    async fn broken_config_ignores_hardware_arrivals() {
        let (tx, commands) = watch::channel(DaemonCommand::Reconnect);
        let (watcher, wake) = mpsc::channel(1);
        assert!(watcher.try_send(()).is_ok());
        let mut controls = Controls { commands, wake };
        let ready = tokio::select! {
            biased;
            _ = controls.next(false) => true,
            () = std::future::ready(()) => false,
        };
        assert!(!ready);
        tx.send_replace(DaemonCommand::Reconnect);
        assert_eq!(controls.next(false).await, Trigger::Reconnect);
        assert_eq!(controls.next(true).await, Trigger::Wake);
    }
}
