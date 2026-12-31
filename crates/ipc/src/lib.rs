#[cfg(target_os = "macos")]
pub mod notifications;
pub mod transport;

use hidpp::features::{
    change_host, device_name, firmware_info, hires_wheel, hosts_info, smart_shift, special_keys,
    thumbwheel, unified_battery, wireless_status,
};
use hidpp::{
    DeviceIndex,
    types::{ControlId, FeatureFlags, FeatureId, FeatureIndex},
};
use serde::{Deserialize, Serialize};

pub const WIRE_VERSION: u32 = 3;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Feature {
    pub id: FeatureId,
    pub index: FeatureIndex,
    pub flags: FeatureFlags,
    pub version: u8,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct DeviceInfo {
    pub session: u64,
    pub unit_id: Option<u32>,
    pub has_profile: bool,
    pub profile_error: Option<String>,
    pub index: DeviceIndex,
    pub product_id: u16,
    pub name: String,
    pub kind: Option<device_name::DeviceType>,
    pub protocol: (u8, u8),
    pub features: Vec<Feature>,
    pub battery_pct: Option<u8>,
    pub charging: Option<bool>,
    pub dpi: Option<u16>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Interface {
    pub vendor_id: u16,
    pub product_id: u16,
    pub name: Option<String>,
}

#[derive(Clone, Debug, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub enum Problem {
    Config,
    NoDevice,
    Timeout,
    InputMonitoring,
    Accessibility,
    Connection,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Status {
    pub version: String,
    pub config_path: std::path::PathBuf,
    pub devices: Vec<DeviceInfo>,
    pub problem: Option<Problem>,
    pub last_action: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum SmartShiftChange {
    Mode(smart_shift::WheelMode),
    AutoDisengage(u8),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum WheelChange {
    HighResolution(bool),
    ToggleInversion,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum ButtonChange {
    Divert,
    Default,
    Remap(ControlId),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum Operation {
    Battery,
    Dpi,
    SmartShift,
    Wheel,
    Thumbwheel,
    Host,
    Firmware,
    Buttons,
    Reporting(ControlId),
    HostOs(u8),
    FriendlyName,
    Wireless,
    SetDpi(u16),
    SetSmartShift(SmartShiftChange),
    SetWheel(WheelChange),
    SetButton(ControlId, ButtonChange),
    Export,
    Import(String),
    Raw {
        feature: FeatureId,
        function: u8,
        params: Vec<u8>,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum Reply {
    Battery(unified_battery::BatteryStatus),
    Dpi(u16),
    SmartShift(smart_shift::SmartShiftState),
    Wheel(hires_wheel::WheelMode),
    Thumbwheel(thumbwheel::ThumbwheelStatus),
    Host(change_host::HostInfo),
    Firmware(Vec<firmware_info::EntityInfo>),
    Buttons(Vec<special_keys::ControlInfo>),
    Reporting(special_keys::ControlReporting),
    HostOs(hosts_info::HostOSVersion),
    FriendlyName(String),
    Wireless(wireless_status::WirelessStatus),
    Export(String),
    Applied,
    Raw(Vec<u8>),
}

#[derive(Debug, Clone, Serialize, Deserialize, thiserror::Error, PartialEq, Eq)]
pub enum Failure {
    #[error("no active device")]
    Offline,
    #[error("device session changed")]
    StaleSession,
    #[error("button {0} is managed by the daemon configuration")]
    ManagedButton(u16),
    #[error("daemon is busy")]
    Busy,
    #[error("{0}")]
    Device(String),
}

#[tarpc::service]
pub trait HidppApi {
    async fn status() -> Status;
    async fn interfaces() -> Result<Vec<Interface>, Failure>;
    async fn reconnect() -> Result<(), Failure>;
    async fn execute(session: u64, operation: Operation) -> Result<Reply, Failure>;
}
