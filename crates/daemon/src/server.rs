use futures::{SinkExt, StreamExt};
use hidpp_ipc::{
    Failure, HidppApi, Interface, Operation, Reply, Status,
    transport::{self, Channel as Mode, Listener},
};
use hidpp_transport::native::NativeEnumerator;
use std::{io, path::Path};
use tarpc::{
    context::Context,
    server::{BaseChannel, Channel},
};
use tokio::{
    sync::{mpsc, oneshot, watch},
    task::JoinSet,
};

use crate::{DaemonCommand, DaemonEvent, Problem};

pub(crate) struct Request {
    pub operation: Operation,
    pub reply: oneshot::Sender<Result<Reply, Failure>>,
}

struct Published {
    status: Status,
    commands: Option<mpsc::Sender<Request>>,
}

#[derive(Clone)]
pub(crate) struct Server {
    state: watch::Sender<Published>,
    control: watch::Sender<DaemonCommand>,
}

impl Server {
    pub fn new(path: &Path, control: watch::Sender<DaemonCommand>) -> Self {
        let status = Status {
            version: env!("CARGO_PKG_VERSION").into(),
            config_path: path.to_owned(),
            active: None,
            problem: None,
            last_action: None,
        };
        Self {
            state: watch::channel(Published {
                status,
                commands: None,
            })
            .0,
            control,
        }
    }

    pub fn activate(&self, info: hidpp_ipc::DeviceInfo) -> mpsc::Receiver<Request> {
        let (tx, rx) = mpsc::channel(16);
        self.state.send_modify(|s| {
            s.status.active = Some(info);
            s.status.problem = None;
            s.commands = Some(tx);
        });
        rx
    }

    pub fn publish(&self, event: &DaemonEvent) {
        self.state.send_if_modified(|s| {
            let status = &mut s.status;
            match event {
                DaemonEvent::Connected { .. } => return false,
                DaemonEvent::BatteryUpdate {
                    percentage,
                    charging,
                } => {
                    if let Some(device) = &mut status.active {
                        device.battery_pct = Some(*percentage);
                        device.charging = Some(*charging);
                    }
                }
                DaemonEvent::ActionExecuted { description } => {
                    status.last_action = Some(description.clone())
                }
                DaemonEvent::Error(Problem::Accessibility) => {
                    status.problem = Some(Problem::Accessibility)
                }
                DaemonEvent::Disconnected | DaemonEvent::Reconnecting | DaemonEvent::Error(_) => {
                    status.active = None;
                    s.commands = None;
                    status.last_action = None;
                    status.problem = match event {
                        DaemonEvent::Error(problem) => Some(*problem),
                        DaemonEvent::Disconnected => Some(Problem::NoDevice),
                        _ => None,
                    };
                }
            }
            true
        });
    }

    pub fn dpi(&self, value: Option<u16>) {
        self.state.send_if_modified(|s| {
            if let Some(device) = &mut s.status.active
                && device.dpi != value
            {
                device.dpi = value;
                true
            } else {
                false
            }
        });
    }

    pub async fn listen(&self, mut listener: Listener) -> io::Result<()> {
        let mut clients = JoinSet::new();
        loop {
            tokio::select! {
                incoming = listener.accept(), if clients.len() < 32 => {
                    let stream = incoming?;
                    let server = self.clone();
                    clients.spawn(async move {
                        if let Err(error) = server.connection(stream).await {
                            tracing::debug!(%error, "IPC connection closed");
                        }
                    });
                }
                Some(result) = clients.join_next(), if !clients.is_empty() => {
                    if let Err(error) = result {tracing::warn!(%error,"IPC handler failed");}
                }
            }
        }
    }

    async fn connection(self, mut stream: transport::Incoming) -> io::Result<()> {
        match transport::accept_channel(&mut stream).await? {
            Mode::Rpc => {
                BaseChannel::with_defaults(transport::framed(stream))
                    .execute(self.serve())
                    .for_each_concurrent(8, |request| request)
                    .await;
            }
            Mode::Events => {
                let mut updates = self.state.subscribe();
                let mut events = transport::framed::<_, (), Status>(stream);
                loop {
                    // Clone and mark seen together so subscribing cannot lose a change.
                    let snapshot = updates.borrow_and_update().status.clone();
                    events.send(snapshot).await?;
                    tokio::select! {
                        _ = events.next() => break,
                        change = updates.changed() => if change.is_err() {break},
                    }
                }
            }
        }
        Ok(())
    }
}

impl HidppApi for Server {
    async fn status(self, _: Context) -> Status {
        self.state.borrow().status.clone()
    }

    async fn interfaces(self, _: Context) -> Result<Vec<Interface>, Failure> {
        let devices = NativeEnumerator::discover()
            .await
            .map_err(|e| Failure::Device(e.to_string()))?;
        Ok(devices
            .enumerate()
            .into_iter()
            .map(|dev| Interface {
                product_id: dev.product_id,
                vendor_id: dev.vendor_id,
                name: dev.name,
            })
            .collect())
    }

    async fn reconnect(self, _: Context) -> Result<(), Failure> {
        let sent = self
            .control
            .send_if_modified(|command| *command != DaemonCommand::Shutdown);
        if sent { Ok(()) } else { Err(Failure::Offline) }
    }

    async fn execute(
        self,
        _: Context,
        session: u64,
        operation: Operation,
    ) -> Result<Reply, Failure> {
        let (reply, response) = oneshot::channel();
        {
            let state = self.state.borrow();
            let active = state.status.active.as_ref().ok_or(Failure::Offline)?;
            if active.session != session {
                return Err(Failure::StaleSession);
            }
            state
                .commands
                .as_ref()
                .ok_or(Failure::Offline)?
                .try_send(Request { operation, reply })
                .map_err(|e| match e {
                    mpsc::error::TrySendError::Full(_) => Failure::Busy,
                    mpsc::error::TrySendError::Closed(_) => Failure::StaleSession,
                })?;
        }
        response.await.map_err(|_| Failure::StaleSession)?
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use hidpp_client::{Client, Error};
    use tokio::net::UnixStream;

    fn example(session: u64) -> hidpp_ipc::DeviceInfo {
        hidpp_ipc::DeviceInfo {
            session,
            index: hidpp::DeviceIndex::BLE_DIRECT,
            product_id: 1,
            name: "Test mouse".into(),
            kind: None,
            protocol: (4, 5),
            features: Vec::new(),
            battery_pct: None,
            charging: None,
            dpi: Some(800),
        }
    }

    fn server() -> (Server, watch::Receiver<DaemonCommand>) {
        let (tx, rx) = watch::channel(DaemonCommand::Reconnect);
        (Server::new(Path::new("/example/config.toml"), tx), rx)
    }

    #[tokio::test]
    async fn clients_share_state_but_cannot_retarget_a_stale_handle() -> anyhow::Result<()> {
        let (server, mut control) = server();
        let (socket, peer) = UnixStream::pair()?;
        let handler = tokio::spawn(server.clone().connection(peer));
        let client = Client::connect_on(socket).await?;
        assert!(matches!(
            client.device(None).await,
            Err(Error::Daemon(Failure::Offline))
        ));
        let mut queue = server.activate(example(1));
        let device = client.device(None).await?;
        assert!(matches!(
            client.device(Some(hidpp::DeviceIndex(2))).await,
            Err(Error::WrongDevice(2))
        ));

        let serve = async {
            let request = queue.recv().await.ok_or(Failure::Offline)?;
            assert!(matches!(request.operation, Operation::SetDpi(1200)));
            server.dpi(Some(1200));
            let _ = request.reply.send(Ok(Reply::Dpi(1200)));
            Ok::<_, Failure>(())
        };
        let (reply, result) = tokio::join!(device.execute(Operation::SetDpi(1200)), serve);
        result?;
        assert!(matches!(reply?, Reply::Dpi(1200)));
        assert_eq!(
            client.status().await?.active.and_then(|d| d.dpi),
            Some(1200)
        );
        let _new_queue = server.activate(example(2));
        assert!(matches!(
            device.execute(Operation::SetDpi(900)).await,
            Err(Error::Daemon(Failure::StaleSession))
        ));
        client.reconnect().await?;
        control.changed().await?;
        drop(device);
        drop(client);
        handler.await??;
        assert_eq!(
            server
                .state
                .borrow()
                .status
                .active
                .as_ref()
                .map(|d| d.session),
            Some(2)
        );
        Ok(())
    }

    #[tokio::test]
    async fn subscriptions_start_with_a_snapshot_and_release_idle_connections() -> anyhow::Result<()>
    {
        let (server, _control) = server();
        let (stream, peer) = UnixStream::pair()?;
        let handler = tokio::spawn(server.clone().connection(peer));
        let stream = transport::open_on(stream, Mode::Events).await?;
        let mut events = transport::framed::<_, Status, ()>(stream);
        assert!(
            events
                .next()
                .await
                .ok_or(Failure::Offline)??
                .active
                .is_none()
        );
        let _requests = server.activate(example(3));
        assert_eq!(
            events
                .next()
                .await
                .ok_or(Failure::Offline)??
                .active
                .map(|d| d.session),
            Some(3)
        );
        server.publish(&DaemonEvent::Disconnected);
        assert_eq!(
            events.next().await.ok_or(Failure::Offline)??.problem,
            Some(Problem::NoDevice)
        );
        drop(events);
        handler.await??;
        Ok(())
    }
}
