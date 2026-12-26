#[derive(Debug, Clone)]
pub(crate) enum DaemonEvent {
    Disconnected,
    Reconnecting,
    BatteryUpdate { percentage: u8, charging: bool },
    ActionExecuted { description: String },
    Error(Problem),
}

pub use hidpp_ipc::Problem;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DaemonCommand {
    Reconnect,
    Shutdown,
}
