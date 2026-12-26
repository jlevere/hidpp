use std::{cell::RefCell, collections::HashMap};

use futures::{
    FutureExt, StreamExt,
    future::{AbortHandle, LocalBoxFuture, abortable},
    stream::FuturesUnordered,
};
use hidpp::DeviceIndex;
use hidpp_device::{Device, DeviceError};
use hidpp_transport::native::{self, Interface, InterfaceChange, NativeEnumerator};
use tracing::warn;

use crate::{Problem, action::Input, classify_error, config::Config, server::Server, session};

type Completion = Option<(String, Result<(), DeviceError>)>;

#[derive(Default)]
struct Interfaces<'a> {
    tasks: FuturesUnordered<LocalBoxFuture<'a, Completion>>,
    handles: HashMap<String, AbortHandle>,
}

impl<'a> Interfaces<'a> {
    fn add(&mut self, path: String, run: impl Future<Output = Result<(), DeviceError>> + 'a) {
        self.handles.entry(path.clone()).or_insert_with(|| {
            let (task, handle) = abortable(run);
            self.tasks
                .push(async move { task.await.ok().map(|result| (path, result)) }.boxed_local());
            handle
        });
    }

    fn remove(&mut self, path: &str) {
        if let Some(handle) = self.handles.remove(path) {
            handle.abort();
        }
    }

    async fn finished(&mut self) -> Option<Result<(), DeviceError>> {
        let (path, result) = self.tasks.next().await.flatten()?;
        self.handles.remove(&path);
        Some(result)
    }
}

pub(crate) async fn run(
    cfg: &Config,
    index: Option<DeviceIndex>,
    input: &RefCell<Input>,
    server: &Server,
) {
    // Register before the snapshot. Duplicate arrivals during enumeration are
    // harmless, and a device arriving between enumeration and setup isn't lost.
    let changes = match native::changes() {
        Ok(events) => events.boxed_local(),
        Err(error) => {
            warn!(%error, "HID notifications unavailable");
            futures::stream::empty().boxed_local()
        }
    };
    let mut changes = changes.fuse();
    let mut interfaces = Interfaces::default();
    let open = |interface: Interface| async move {
        #[cfg(target_os = "macos")]
        let guard = crate::platform::PowerAssertion::prevent_idle_sleep("HID++ discovery");
        let transport = interface.connect().await?;
        let endpoints = Device::discover(transport, index).await?;
        #[cfg(target_os = "macos")]
        drop(guard);
        let mut sessions: FuturesUnordered<_> = endpoints
            .into_iter()
            .map(|endpoint| session::run(cfg, endpoint, input, server))
            .collect();
        while let Some(result) = sessions.next().await {
            if let Err(error) = result {
                if sessions.is_empty() {
                    return Err(error);
                }
                warn!(%error, "receiver slot failed");
            }
        }
        Ok(())
    };
    match NativeEnumerator::discover().await {
        Ok(snapshot) => {
            for interface in snapshot.into_interfaces() {
                interfaces.add(interface.path(), open(interface));
            }
            if interfaces.tasks.is_empty() {
                server.idle(Some(Problem::NoDevice));
            }
        }
        Err(error) => {
            warn!(%error, "HID enumeration failed");
            server.idle(Some(classify_error(&error.into())));
        }
    }
    loop {
        tokio::select! {
            biased;
            // Drain cancellations before accepting a replacement at the same path.
            result = interfaces.finished(), if !interfaces.tasks.is_empty() => {
                if let Some(Err(error)) = result {
                    warn!(%error, "device session failed");
                    server.idle(Some(classify_error(&error)));
                } else if interfaces.handles.is_empty() {
                    server.idle(Some(Problem::NoDevice));
                }
            }
            Some(change) = changes.next() => match change {
                InterfaceChange::Added(interface) => {
                    interfaces.add(interface.path(), open(interface));
                }
                InterfaceChange::Removed(path) => interfaces.remove(&path),
            },
            // With no watcher or devices the outer supervisor waits for user
            // reconnect, system wake or shutdown.
            else => return,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::sync::oneshot;

    #[tokio::test]
    async fn duplicate_arrivals_and_other_session_failures_leave_the_reader_alive() {
        let mut interfaces = Interfaces::default();
        let (tx, rx) = oneshot::channel::<()>();
        interfaces.add("a".into(), async {
            let _ = rx.await;
            Ok(())
        });
        interfaces.add("a".into(), async { Ok(()) });
        interfaces.add("b".into(), async { Err(DeviceError::PingFailed) });
        assert_eq!(interfaces.tasks.len(), 2);
        assert!(matches!(
            interfaces.finished().await,
            Some(Err(DeviceError::PingFailed))
        ));
        assert!(interfaces.handles.contains_key("a"));
        assert!(tx.send(()).is_ok());
        assert!(matches!(interfaces.finished().await, Some(Ok(()))));
        assert!(interfaces.handles.is_empty());
    }

    #[tokio::test]
    async fn removing_during_setup_releases_the_path_and_cancels_only_that_reader() {
        let mut interfaces = Interfaces::default();
        let (tx, rx) = oneshot::channel::<()>();
        interfaces.add("a".into(), async {
            let _ = rx.await;
            Ok(())
        });
        interfaces.add("b".into(), std::future::pending());
        assert!(interfaces.finished().now_or_never().is_none());
        interfaces.remove("a");
        assert!(interfaces.finished().await.is_none());
        assert!(tx.is_closed());
        interfaces.add("a".into(), async { Ok(()) });
        assert!(matches!(interfaces.finished().await, Some(Ok(()))));
        assert!(interfaces.handles.contains_key("b"));
    }
}
