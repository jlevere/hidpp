use futures::Stream;
use hidpp::DeviceIndex;
pub use hidpp_ipc::{
    ButtonChange, DeviceInfo, Failure, Interface, Operation, Problem, Reply, SmartShiftChange,
    Status, WheelChange,
};
use hidpp_ipc::{
    HidppApiClient,
    transport::{self, Channel},
};
use std::io;
use tarpc::{
    client::{Config, RpcError},
    context,
};

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("hidppd is unavailable, start the service or run 'hidppd run': {0}")]
    Unavailable(io::Error),
    #[error("cannot connect to hidppd: {0}")]
    Connect(io::Error),
    #[error("hidppd RPC failed: {0}")]
    Rpc(#[from] RpcError),
    #[error(transparent)]
    Daemon(#[from] Failure),
    #[error("device index {0:02X} is not active")]
    WrongDevice(u8),
}

impl From<io::Error> for Error {
    fn from(e: io::Error) -> Self {
        match e.kind() {
            io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused => Self::Unavailable(e),
            _ => Self::Connect(e),
        }
    }
}

#[derive(Clone)]
pub struct Client(HidppApiClient);

impl Client {
    pub async fn connect() -> Result<Self, Error> {
        Ok(Self::from_rpc(transport::open(Channel::Rpc).await?))
    }

    pub async fn connect_on(stream: transport::Connection) -> Result<Self, Error> {
        Ok(Self::from_rpc(
            transport::open_on(stream, Channel::Rpc).await?,
        ))
    }

    fn from_rpc(stream: transport::Connection) -> Self {
        Self(HidppApiClient::new(Config::default(), transport::framed(stream)).spawn())
    }

    pub async fn status(&self) -> Result<Status, Error> {
        Ok(self.0.status(context::current()).await?)
    }

    pub async fn interfaces(&self) -> Result<Vec<Interface>, Error> {
        Ok(self.0.interfaces(context::current()).await??)
    }

    pub async fn reconnect(&self) -> Result<(), Error> {
        Ok(self.0.reconnect(context::current()).await??)
    }

    pub async fn subscribe() -> Result<impl Stream<Item = io::Result<Status>> + Unpin, Error> {
        let stream = transport::open(Channel::Events).await?;
        Ok(transport::framed::<_, Status, ()>(stream))
    }

    pub async fn device(&self, index: Option<DeviceIndex>) -> Result<Device, Error> {
        let info = self.status().await?.active.ok_or(Failure::Offline)?;
        if let Some(index) = index
            && index != info.index
        {
            return Err(Error::WrongDevice(index.0));
        }
        Ok(Device {
            rpc: self.0.clone(),
            info,
        })
    }
}

pub struct Device {
    rpc: HidppApiClient,
    info: DeviceInfo,
}

impl Device {
    pub fn info(&self) -> &DeviceInfo {
        &self.info
    }

    pub async fn execute(&self, operation: Operation) -> Result<Reply, Error> {
        Ok(self
            .rpc
            .execute(context::current(), self.info.session, operation)
            .await??)
    }
}
