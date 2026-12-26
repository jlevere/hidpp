use hidpp::DeviceIndex;
use hidpp_device::Device;
use hidpp_transport::native::watch_arrivals;
use tokio::sync::broadcast;
use tracing::{info, warn};

use crate::session::format_hex;

pub async fn run_listen_only(index_override: Option<DeviceIndex>) -> anyhow::Result<()> {
    // Diagnostic mode must never open a second session beside the service.
    let mut guard = hidpp_ipc::transport::Listener::bind()?;
    let logging = listen(index_override);
    tokio::pin!(logging);
    loop {
        tokio::select! {
            result = &mut logging => return result,
            result = guard.accept() => drop(result?),
        }
    }
}

async fn listen(index_override: Option<DeviceIndex>) -> anyhow::Result<()> {
    info!("listen-only mode");
    let (tx, mut arrivals) = tokio::sync::mpsc::channel(1);
    watch_arrivals(tx)?;
    loop {
        if let Err(err) = log_notifications(index_override).await {
            warn!("{err}");
        }
        anyhow::ensure!(arrivals.recv().await.is_some(), "device watcher stopped");
    }
}

async fn log_notifications(index_override: Option<DeviceIndex>) -> anyhow::Result<()> {
    let device = Device::open_first(index_override).await?;

    let mut rx = device.subscribe();
    loop {
        match rx.recv().await {
            Ok(report) if !report.is_from(device.device_index()) => continue,
            Ok(report) => {
                let feature_index = report.feature_index();
                let function_id = report.function_id();
                let params = report.params();
                let feature_id = device.feature_id_for_index(feature_index);
                let feature_name = feature_id
                    .and_then(hidpp::feature_id::feature_name)
                    .unwrap_or("Unknown");
                let fid = feature_id.map_or(0, |id| id.0);
                let hex = format_hex(params);
                info!("{feature_name} (0x{fid:04X}) fn={} [{hex}]", function_id.0);
            }
            Err(broadcast::error::RecvError::Lagged(n)) => warn!("dropped {n}"),
            Err(broadcast::error::RecvError::Closed) => return Ok(()),
        }
    }
}
