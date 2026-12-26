use std::{cell::RefCell, collections::HashMap, sync::Arc};

use futures::{
    FutureExt, StreamExt,
    future::{AbortHandle, LocalBoxFuture, abortable},
    stream::FuturesUnordered,
};
use hidpp::{DeviceIndex, receiver::Link};
use hidpp_device::{Device, DeviceError, Endpoint};
use hidpp_transport::native::{self, Interface, InterfaceChange, NativeEnumerator};
use tokio::sync::watch;
use tracing::warn;

use crate::{Problem, action::Input, classify_error, config::Profiles, server::Server, session};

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

async fn follow_slot<T>(
    mut link: watch::Receiver<Option<Link>>,
    initial: Option<T>,
    mut run: impl AsyncFnMut(Option<T>),
) {
    let mut online = initial.is_some();
    let mut endpoint = initial;
    loop {
        tokio::select! {
            biased;
            // Link changes supersede both an initial probe and in-flight work.
            change = link.changed() => {
                if change.is_err() { return; }
                online = *link.borrow_and_update() == Some(Link::Online);
                endpoint = None;
            }
            () = run(endpoint.take()), if online => {
                // Setup failed or the session ended. Only a new device event
                // may start another session.
                online = false;
            }
        }
    }
}

async fn open_interface(
    interface: Interface,
    index: Option<DeviceIndex>,
    cfg: &Profiles,
    input: &RefCell<Input>,
    server: &Server,
) -> Result<(), DeviceError> {
    #[cfg(target_os = "macos")]
    let guard = crate::platform::PowerAssertion::prevent_idle_sleep("HID++ discovery");
    let transport = Arc::new(interface.connect().await?);
    if index != Some(DeviceIndex::BLE_DIRECT)
        && let Err(error) = transport.enable_link_events().await
    {
        warn!(%error, "could not enable receiver link events");
    }
    let discovered = Device::discover(transport.clone(), index).await;
    #[cfg(target_os = "macos")]
    drop(guard);
    let mut endpoints = match discovered {
        Ok(endpoints) => endpoints,
        Err(
            error @ (DeviceError::PingFailed
            | DeviceError::Transport(hidpp_transport::TransportError::Timeout)),
        ) if index != Some(DeviceIndex::BLE_DIRECT) => {
            server.idle(Some(classify_error(&error)));
            Vec::new()
        }
        Err(error) => return Err(error),
    };
    if endpoints
        .first()
        .is_some_and(|e| transport.slot_link(e.index()).is_none())
        && let Some(direct) = endpoints.pop()
    {
        return session::run(cfg, direct, input, server).await;
    }

    let mut slots = FuturesUnordered::new();
    for &slot in DeviceIndex::PROBE_ORDER {
        if index.is_some_and(|pinned| pinned != slot) {
            continue;
        }
        let Some(link) = transport.slot_link(slot) else {
            continue;
        };
        let initial = endpoints
            .iter()
            .position(|e| e.index() == slot)
            .map(|i| endpoints.swap_remove(i));
        let transport = transport.clone();
        slots.push(follow_slot(link, initial, async move |endpoint| {
            let result = async {
                let endpoint = match endpoint {
                    Some(endpoint) => endpoint,
                    None => Endpoint::connect(transport.clone(), slot).await?,
                };
                session::run(cfg, endpoint, input, server).await
            }
            .await;
            if let Err(error) = result {
                warn!(%error, slot = slot.0, "receiver slot failed");
                server.idle(Some(classify_error(&error)));
            }
        }));
    }
    while slots.next().await.is_some() {}
    Ok(())
}

pub(crate) async fn run(
    cfg: &Profiles,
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
    let open = |interface| open_interface(interface, index, cfg, input, server);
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
    async fn empty_receiver_wakes_and_cancels_a_slot_even_if_sleep_and_wake_coalesce()
    -> anyhow::Result<()> {
        let (tx, rx) = watch::channel(None);
        let (opened, mut events) = tokio::sync::mpsc::unbounded_channel();
        let slot = follow_slot(rx, None::<()>, async |initial| {
            assert!(initial.is_none());
            let (alive, dropped) = oneshot::channel::<()>();
            assert!(opened.send(dropped).is_ok());
            std::future::pending::<()>().await;
            drop(alive);
        });
        tokio::pin!(slot);
        assert!(slot.as_mut().now_or_never().is_none());
        assert!(events.try_recv().is_err());
        tx.send_replace(Some(Link::Online));
        assert!(slot.as_mut().now_or_never().is_none());
        let mut first = events.try_recv()?;
        tx.send_replace(Some(Link::Offline));
        tx.send_replace(Some(Link::Online));
        assert!(slot.as_mut().now_or_never().is_none());
        assert!(matches!(
            first.try_recv(),
            Err(oneshot::error::TryRecvError::Closed)
        ));
        let mut second = events.try_recv()?;
        tx.send_replace(Some(Link::Offline));
        assert!(slot.as_mut().now_or_never().is_none());
        assert!(matches!(
            second.try_recv(),
            Err(oneshot::error::TryRecvError::Closed)
        ));
        assert!(events.try_recv().is_err());
        drop(tx);
        slot.await;
        Ok(())
    }

    #[tokio::test]
    async fn offline_event_during_discovery_invalidates_initial_probe() {
        let (tx, rx) = watch::channel(None);
        tx.send_replace(Some(Link::Offline));
        let calls = std::cell::Cell::new(0);
        let slot = follow_slot(rx, Some(1), async |_| calls.set(calls.get() + 1));
        tokio::pin!(slot);
        assert!(slot.as_mut().now_or_never().is_none());
        assert_eq!(calls.get(), 0);
        tx.send_replace(Some(Link::Online));
        assert!(slot.as_mut().now_or_never().is_none());
        assert_eq!(calls.get(), 1);
        drop(tx);
        slot.await;
    }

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
