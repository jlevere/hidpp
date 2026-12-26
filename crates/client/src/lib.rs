use futures::Stream;
use hidpp::{
    DeviceIndex,
    features::{
        change_host, firmware_info, hires_wheel, hosts_info, smart_shift, special_keys, thumbwheel,
        unified_battery, wireless_status,
    },
    types::{ControlId, FeatureId},
};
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
    #[error("multiple devices match, use 'hidpp list' and select one with --session <id>")]
    Ambiguous,
    #[error("unexpected response from hidppd")]
    UnexpectedReply,
}

impl From<io::Error> for Error {
    fn from(e: io::Error) -> Self {
        match e.kind() {
            io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused => Self::Unavailable(e),
            _ => Self::Connect(e),
        }
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub enum Selector {
    #[default]
    Auto,
    Index(DeviceIndex),
    Session(u64),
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
        self.select(index.map_or(Selector::Auto, Selector::Index))
            .await
    }

    pub async fn select(&self, selector: Selector) -> Result<Device, Error> {
        let devices = self.status().await?.devices;
        if devices.is_empty() {
            return Err(Failure::Offline.into());
        }
        let mut matches = devices.into_iter().filter(|device| match selector {
            Selector::Auto => true,
            Selector::Index(index) => index == device.index,
            Selector::Session(id) => id == device.session,
        });
        let info = matches.next().ok_or_else(|| match selector {
            Selector::Index(index) => Error::WrongDevice(index.0),
            _ => Failure::StaleSession.into(),
        })?;
        if matches.next().is_some() {
            return Err(Error::Ambiguous);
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

macro_rules! query {
    ($name:ident, $variant:ident, $result:ty) => {
        pub async fn $name(&self) -> Result<$result, Error> {
            match self.execute(Operation::$variant).await? {
                Reply::$variant(value) => Ok(value),
                _ => Err(Error::UnexpectedReply),
            }
        }
    };
}

impl Device {
    pub fn supports(&self, id: FeatureId) -> bool {
        self.info.features.iter().any(|f| f.id == id)
    }

    query!(battery_status, Battery, unified_battery::BatteryStatus);
    query!(dpi_get, Dpi, u16);
    query!(smart_shift_get, SmartShift, smart_shift::SmartShiftState);
    query!(hires_wheel_get_mode, Wheel, hires_wheel::WheelMode);
    query!(
        thumbwheel_get_status,
        Thumbwheel,
        thumbwheel::ThumbwheelStatus
    );
    query!(host_info, Host, change_host::HostInfo);
    query!(firmware_info, Firmware, Vec<firmware_info::EntityInfo>);
    query!(special_keys_list, Buttons, Vec<special_keys::ControlInfo>);
    query!(friendly_name, FriendlyName, String);
    query!(wireless_status, Wireless, wireless_status::WirelessStatus);
    query!(export_config, Export, String);

    pub async fn host_os_version(&self, i: u8) -> Result<hosts_info::HostOSVersion, Error> {
        match self.execute(Operation::HostOs(i)).await? {
            Reply::HostOs(value) => Ok(value),
            _ => Err(Error::UnexpectedReply),
        }
    }

    pub async fn special_key_reporting(
        &self,
        id: ControlId,
    ) -> Result<special_keys::ControlReporting, Error> {
        match self.execute(Operation::Reporting(id)).await? {
            Reply::Reporting(value) => Ok(value),
            _ => Err(Error::UnexpectedReply),
        }
    }
}
