use std::cell::RefCell;

use hidpp::report::LongReport;
use hidpp::types::ControlId;
use hidpp::{feature_id, features::unified_battery};
use hidpp_device::{Device, DeviceError, Endpoint};
use tokio::sync::broadcast;
use tracing::{debug, info, warn};

use crate::action::{self, ActionOutcome};
use crate::bridge::DaemonEvent;
use crate::config::Config;
use crate::gesture::{self, GestureTracker};

/// Divert flag constants for SetCtrlIdReporting (0x1B04 fn3).
///
/// SET request flags byte layout:
///   bit 0: divert (1 = divert to software)
///   bit 1: dvalid (1 = this write changes the divert bit)
///   bit 4: rawXY  (1 = enable raw XY delta reporting)
///   bit 5: rvalid (1 = this write changes the rawXY bit)
///
/// GET/SET response flags byte layout (different — state bits only):
///   bit 0: diverted
///   bit 1: rawXY enabled
///   bit 2: persist enabled
const DIVERT_FLAGS: u8 = 0x03;
const DIVERT_RAW_XY_FLAGS: u8 = 0x33;

async fn device_config(cfg: &Config, device: &Device) -> Config {
    if !device.supports(feature_id::SPECIAL_KEYS_V4) || cfg.all_diverted_cids().next().is_none() {
        return Config::default();
    }
    match device.special_keys_list().await {
        Ok(controls) => cfg.for_controls(controls.iter().map(|control| control.cid.0)),
        Err(error) => {
            warn!(%error, "could not identify controls, skipping button mappings");
            Config::default()
        }
    }
}

async fn apply_mappings(cfg: &Config, device: &Device) {
    // Auto-divert configured buttons.
    for cid in cfg.all_diverted_cids() {
        let flags = if cfg.is_gesture_cid(cid) {
            DIVERT_RAW_XY_FLAGS
        } else {
            DIVERT_FLAGS
        };
        match device
            .special_key_set_reporting(ControlId(cid), flags, ControlId(0), 0)
            .await
        {
            Ok(r) => {
                let mode = if cfg.is_gesture_cid(cid) {
                    if r.is_diverted() && r.raw_xy_enabled() {
                        "diverted+rawXY"
                    } else {
                        "divert+rawXY failed"
                    }
                } else if r.is_diverted() {
                    "diverted"
                } else {
                    "divert failed"
                };
                info!("CID {cid} (0x{cid:04X}): {mode}");
            }
            Err(e) => warn!("failed to divert CID {cid}: {e}"),
        }
    }
}

async fn setup(cfg: &Config, device: &Device) -> (Config, hidpp_ipc::DeviceInfo) {
    let cfg = device_config(cfg, device).await;
    let name = device.name().to_string();

    // Read initial state for the tray.
    let battery = if device.supports(feature_id::UNIFIED_BATTERY) {
        device.battery_status().await.ok()
    } else {
        None
    };
    let dpi = if device.supports(feature_id::ADJUSTABLE_DPI) {
        device.dpi_get().await.ok()
    } else {
        None
    };

    apply_mappings(&cfg, device).await;

    let info = hidpp_ipc::DeviceInfo {
        session: 0,
        index: device.device_index(),
        product_id: device.product_id(),
        name,
        kind: device.device_type().copied(),
        protocol: device.protocol_version(),
        features: device
            .features()
            .map(|f| hidpp_ipc::Feature {
                id: f.id,
                index: f.index,
                flags: f.flags,
                version: f.version,
            })
            .collect(),
        battery_pct: battery.as_ref().map(|b| b.percentage),
        charging: battery.map(|b| b.charging == unified_battery::ChargingStatus::Charging),
        dpi,
    };
    (cfg, info)
}

pub(crate) async fn run(
    cfg: &Config,
    endpoint: Endpoint,
    input: &RefCell<action::Input>,
    server: &crate::server::Server,
) -> Result<(), DeviceError> {
    #[cfg(target_os = "macos")]
    let guard = crate::platform::PowerAssertion::prevent_idle_sleep("HID++ device setup");
    let device = endpoint.open().await?;
    let rx = device.subscribe();
    let (cfg, info) = setup(cfg, &device).await;
    #[cfg(target_os = "macos")]
    drop(guard);
    let (session, requests) = server.activate(info);
    // Notifications may need the same writer as an in-flight RPC. Keep both
    // futures runnable while either is waiting for a HID transaction.
    tokio::select! {
        () = crate::operations::process(&device, &cfg, &session, requests) => Ok(()),
        result = notifications(&device, &cfg, &session, input, rx) => result,
    }
}

async fn notifications(
    device: &Device,
    cfg: &Config,
    session: &crate::server::Session<'_>,
    input: &RefCell<action::Input>,
    mut rx: broadcast::Receiver<LongReport>,
) -> Result<(), DeviceError> {
    let emit = |event| session.publish(event);
    // Check Accessibility permission early so the user sees the error immediately.
    if !input.borrow_mut().initialize() {
        emit(DaemonEvent::PermissionDenied);
    }

    let mut gestures = GestureTracker::new();

    loop {
        match rx.recv().await {
            Ok(report) if !report.is_from(device.device_index()) => continue,
            Ok(report) => {
                let feature = device.feature_id_for_index(report.feature_index());
                if feature == Some(feature_id::WIRELESS_STATUS)
                    && hidpp::features::wireless_status::requests_reconfiguration(&report)
                {
                    gestures = GestureTracker::new();
                    apply_mappings(cfg, device).await;
                } else {
                    handle_notification(
                        feature,
                        &report,
                        cfg,
                        &mut gestures,
                        &mut input.borrow_mut(),
                        &emit,
                    );
                }
            }
            Err(broadcast::error::RecvError::Lagged(n)) => {
                gestures = GestureTracker::new();
                warn!("dropped {n} notifications");
            }
            Err(broadcast::error::RecvError::Closed) => return Ok(()),
        }
    }
}

/// Execute an action, log it with CID context, and surface the short
/// form to the tray's "Last:" line.
fn execute_and_notify(
    input: &mut action::Input,
    action: &crate::config::Action,
    log_desc: &str,
    tray_desc: &str,
    emit: &dyn Fn(DaemonEvent),
) {
    match input.execute(action) {
        ActionOutcome::Executed => {
            info!("{log_desc}");
            emit(DaemonEvent::ActionExecuted {
                description: tray_desc.to_string(),
            });
        }
        ActionOutcome::PermissionDenied => {
            emit(DaemonEvent::PermissionDenied);
        }
        ActionOutcome::Failed => {
            // Error already logged inside action::execute.
        }
    }
}

/// Format the first 8 bytes of params as a hex string.
pub(crate) fn format_hex(params: &[u8]) -> String {
    params
        .iter()
        .take(8)
        .map(|b| format!("{b:02X}"))
        .collect::<Vec<_>>()
        .join(" ")
}

fn handle_notification(
    feature_id: Option<hidpp::FeatureId>,
    report: &LongReport,
    cfg: &Config,
    gestures: &mut GestureTracker,
    input: &mut action::Input,
    emit: &dyn Fn(DaemonEvent),
) {
    let function_id = report.function_id();
    let params = report.params();
    let fid = feature_id.map_or(0, |id| id.0);

    match fid {
        // SpecialKeys v4 — diverted button press/release (fn=0).
        0x1B04 if function_id.0 == 0 => {
            let (released, pressed) = gestures.update_buttons(params);
            for cid in released {
                let Some(gesture_cfg) = cfg.gestures.get(&cid) else {
                    continue;
                };
                let Some(result) = gestures.button_released(cid, gesture_cfg.threshold) else {
                    continue;
                };
                let (desc, action) = match &result {
                    gesture::GestureResult::Direction(d) => {
                        let dir_name = d.to_string();
                        let a = match d {
                            gesture::GestureDirection::Up => gesture_cfg.up.as_ref(),
                            gesture::GestureDirection::Down => gesture_cfg.down.as_ref(),
                            gesture::GestureDirection::Left => gesture_cfg.left.as_ref(),
                            gesture::GestureDirection::Right => gesture_cfg.right.as_ref(),
                        };
                        (format!("swipe {dir_name}"), a)
                    }
                    gesture::GestureResult::Tap => ("tap".to_string(), gesture_cfg.tap.as_ref()),
                };
                if let Some(action) = action {
                    let action_desc = action.description();
                    let tray_desc = format!("{desc} → {action_desc}");
                    execute_and_notify(
                        input,
                        action,
                        &format!("gesture CID {cid}: {tray_desc}"),
                        &tray_desc,
                        emit,
                    );
                } else {
                    info!("gesture CID {cid}: {desc} (no action mapped)");
                }
            }

            // Button(s) pressed.
            for cid in pressed {
                if cfg.is_gesture_cid(cid) {
                    gestures.button_pressed(cid);
                } else if let Some(action) = cfg.buttons.get(&cid) {
                    let desc = action.description();
                    execute_and_notify(
                        input,
                        action,
                        &format!("button CID {cid}: {desc}"),
                        desc,
                        emit,
                    );
                }
            }
        }

        // SpecialKeys v4 — diverted rawXY event (fn=1).
        0x1B04 if function_id.0 == 1 && params.len() >= 4 => {
            let dx = i16::from_be_bytes([params[0], params[1]]);
            let dy = i16::from_be_bytes([params[2], params[3]]);
            gestures.feed_raw_xy(dx, dy);
        }

        // UnifiedBattery — battery status change (push notification).
        0x1004 if function_id.0 == 0 && params.len() >= 3 => {
            if let Ok(battery) = unified_battery::decode_get_status(report) {
                info!("battery {}%", battery.percentage);
                emit((&battery).into());
            }
        }

        _ => {
            let hex = format_hex(params);
            debug!(
                "unhandled notification: feature=0x{fid:04X} fn={} [{hex}]",
                function_id.0,
            );
        }
    }
}
