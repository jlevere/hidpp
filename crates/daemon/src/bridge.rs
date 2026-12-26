#[derive(Debug, Clone)]
pub(crate) enum DaemonEvent {
    Dpi(Option<u16>),
    Profile {
        dpi: Option<u16>,
        error: Option<String>,
    },
    BatteryUpdate {
        percentage: u8,
        charging: bool,
    },
    ActionExecuted {
        description: String,
    },
    PermissionDenied,
}

impl From<&hidpp::features::unified_battery::BatteryStatus> for DaemonEvent {
    fn from(status: &hidpp::features::unified_battery::BatteryStatus) -> Self {
        Self::BatteryUpdate {
            percentage: status.percentage,
            charging: status.charging == hidpp::features::unified_battery::ChargingStatus::Charging,
        }
    }
}

pub use hidpp_ipc::Problem;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DaemonCommand {
    Reconnect,
    Shutdown,
}
