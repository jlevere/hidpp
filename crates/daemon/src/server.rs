use futures::{SinkExt, StreamExt};
use hidpp_ipc::{
    DeviceInfo, Failure, HidppApi, Interface, Operation, Reply, Status,
    transport::{self, Channel as Mode, Listener},
};
use hidpp_transport::native::NativeEnumerator;
use std::{
    collections::BTreeMap,
    io,
    path::{Path, PathBuf},
    time::SystemTime,
};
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

struct Active {
    info: DeviceInfo,
    commands: mpsc::Sender<Request>,
}

struct Published {
    config_path: PathBuf,
    sessions: BTreeMap<u64, Active>,
    problem: Option<Problem>,
    last_action: Option<(u64, String)>,
    next_id: u64,
}

impl Published {
    fn snapshot(&self) -> Status {
        Status {
            version: env!("CARGO_PKG_VERSION").into(),
            config_path: self.config_path.clone(),
            devices: self.sessions.values().map(|s| s.info.clone()).collect(),
            problem: self.problem,
            last_action: self.last_action.as_ref().map(|(_, text)| text.clone()),
        }
    }
}

#[derive(Clone)]
pub(crate) struct Server {
    state: watch::Sender<Published>,
    control: watch::Sender<DaemonCommand>,
}

// The device task owns this registration. Cancellation removes the command
// route and its status in the same watch update.
pub(crate) struct Session<'a> {
    server: &'a Server,
    id: u64,
}

impl Drop for Session<'_> {
    fn drop(&mut self) {
        self.server.state.send_modify(|s| {
            s.sessions.remove(&self.id);
            if s.last_action.as_ref().is_some_and(|(id, _)| *id == self.id) {
                s.last_action = None;
            }
            if s.sessions.is_empty() {
                s.problem = Some(Problem::NoDevice);
            }
        });
    }
}

impl Session<'_> {
    pub fn publish(&self, event: DaemonEvent) {
        self.server.state.send_if_modified(|s| {
            let Some(device) = s.sessions.get_mut(&self.id) else {
                return false;
            };
            let info = &mut device.info;
            match event {
                DaemonEvent::BatteryUpdate {
                    percentage,
                    charging,
                } => {
                    if (info.battery_pct, info.charging) == (Some(percentage), Some(charging)) {
                        return false;
                    }
                    info.battery_pct = Some(percentage);
                    info.charging = Some(charging);
                }
                DaemonEvent::Profile { dpi, error } => {
                    if info.dpi == dpi && info.profile_error == error {
                        return false;
                    }
                    info.dpi = dpi;
                    info.profile_error = error;
                }
                DaemonEvent::Dpi(value) => {
                    if info.dpi == value {
                        return false;
                    }
                    info.dpi = value;
                }
                DaemonEvent::ActionExecuted { description } => {
                    s.last_action = Some((self.id, description));
                }
                DaemonEvent::PermissionDenied => s.problem = Some(Problem::Accessibility),
            }
            true
        });
    }
}

impl Server {
    pub fn new(path: &Path, control: watch::Sender<DaemonCommand>) -> Self {
        let state = Published {
            config_path: path.to_owned(),
            sessions: BTreeMap::new(),
            problem: None,
            last_action: None,
            // Start each daemon in a fresh range so a saved CLI selector
            // doesn't normally refer to a different device across restarts.
            next_id: SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .unwrap_or_default()
                .as_micros() as u64,
        };
        Self {
            state: watch::channel(state).0,
            control,
        }
    }

    pub fn activate(&self, mut info: DeviceInfo) -> (Session<'_>, mpsc::Receiver<Request>) {
        let (commands, rx) = mpsc::channel(16);
        let mut session = Session {
            server: self,
            id: 0,
        };
        self.state.send_modify(|s| {
            session.id = s.next_id;
            s.next_id += 1;
            info.session = session.id;
            s.sessions.insert(session.id, Active { info, commands });
            if s.problem != Some(Problem::Accessibility) {
                s.problem = None;
            }
        });
        (session, rx)
    }

    pub fn idle(&self, problem: Option<Problem>) {
        self.state.send_if_modified(|s| {
            if !s.sessions.is_empty() || s.problem == problem {
                return false;
            }
            s.problem = problem;
            true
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
                    let snapshot = updates.borrow_and_update().snapshot();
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
        self.state.borrow().snapshot()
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
            if state.sessions.is_empty() {
                return Err(Failure::Offline);
            }
            state
                .sessions
                .get(&session)
                .ok_or(Failure::StaleSession)?
                .commands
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

    fn example() -> hidpp_ipc::DeviceInfo {
        hidpp_ipc::DeviceInfo {
            session: 0,
            unit_id: Some(0x0012abcd),
            has_profile: false,
            profile_error: None,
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
        let (first, mut queue) = server.activate(example());
        let device = client.device(None).await?;
        assert!(matches!(
            client.device(Some(hidpp::DeviceIndex(2))).await,
            Err(Error::WrongDevice(2))
        ));

        let serve = async {
            let request = queue.recv().await.ok_or(Failure::Offline)?;
            assert!(matches!(request.operation, Operation::SetDpi(1200)));
            first.publish(DaemonEvent::Dpi(Some(1200)));
            let _ = request.reply.send(Ok(Reply::Dpi(1200)));
            Ok::<_, Failure>(())
        };
        let (reply, result) = tokio::join!(device.execute(Operation::SetDpi(1200)), serve);
        result?;
        assert!(matches!(reply?, Reply::Dpi(1200)));
        assert_eq!(
            client.status().await?.devices.first().and_then(|d| d.dpi),
            Some(1200)
        );
        let (second, mut other) = server.activate(example());
        assert!(matches!(client.device(None).await, Err(Error::Ambiguous)));
        assert!(matches!(
            client.device(Some(hidpp::DeviceIndex::BLE_DIRECT)).await,
            Err(Error::Ambiguous)
        ));
        second.publish(DaemonEvent::BatteryUpdate {
            percentage: 61,
            charging: false,
        });
        let status = client.status().await?;
        assert_eq!(status.devices.len(), 2);
        assert_eq!(status.devices[0].battery_pct, None);
        assert_eq!(status.devices[1].battery_pct, Some(61));
        assert_eq!(status.devices[1].dpi, Some(800));
        let target = client
            .select(hidpp_client::Selector::Session(second.id))
            .await?;
        let serve = async {
            let request = other.recv().await.ok_or(Failure::Offline)?;
            assert!(queue.try_recv().is_err());
            let _ = request.reply.send(Ok(Reply::Dpi(800)));
            Ok::<_, Failure>(())
        };
        let (reply, served) = tokio::join!(target.execute(Operation::Dpi), serve);
        served?;
        assert!(matches!(reply?, Reply::Dpi(800)));
        drop(target);
        let old_id = first.id;
        drop(first);
        assert!(matches!(
            client.select(hidpp_client::Selector::Session(old_id)).await,
            Err(Error::Daemon(Failure::StaleSession))
        ));
        assert_eq!(client.device(None).await?.info().session, second.id);
        assert!(matches!(
            device.execute(Operation::SetDpi(900)).await,
            Err(Error::Daemon(Failure::StaleSession))
        ));
        client.reconnect().await?;
        control.changed().await?;
        drop(device);
        drop(client);
        handler.await??;
        assert_eq!(server.state.borrow().sessions.len(), 1);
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
                .devices
                .is_empty()
        );
        let (session, _requests) = server.activate(example());
        assert_eq!(
            events
                .next()
                .await
                .ok_or(Failure::Offline)??
                .devices
                .first()
                .map(|d| d.session),
            Some(session.id)
        );
        drop(session);
        assert_eq!(
            events.next().await.ok_or(Failure::Offline)??.problem,
            Some(Problem::NoDevice)
        );
        drop(events);
        handler.await??;
        Ok(())
    }
}
