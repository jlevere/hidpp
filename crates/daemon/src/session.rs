use std::{cell::RefCell, time::Duration};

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

/// How long after a gesture-button press we wait for the first rawXY
/// event. If none arrives in this window while the button is still held,
/// we assume the firmware silently dropped its rawXY divert and re-issue
/// it. The window only exists during a held press — never a free-running
/// timer.
const XY_VALIDATION_WINDOW: Duration = Duration::from_millis(150);

/// Side effect requested by `handle_notification` on the rawXY validation
/// deadline.
enum DeadlineUpdate {
    /// A gesture button was pressed — arm the validation window.
    Arm,
    /// rawXY arrived or the button was released — clear the window.
    Clear,
}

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

    // rawXY validation deadline. Some(t) means a gesture button is held
    // and we expect rawXY by time t. Cleared by either the first rawXY
    // (proof divert is live) or the button release. If it fires, the
    // firmware almost certainly dropped its volatile rawXY divert and
    // we re-issue divert on all gesture CIDs.
    let mut xy_deadline: Option<tokio::time::Instant> = None;

    loop {
        tokio::select! {
            result = rx.recv() => {
                match result {
                    Ok(report) if !report.is_from(device.device_index()) => continue,
                    Ok(report) => {
                        match handle_notification(device, &report, cfg, &mut gestures, &mut input.borrow_mut(), &emit) {
                            Some(DeadlineUpdate::Arm) => {
                                xy_deadline = Some(tokio::time::Instant::now() + XY_VALIDATION_WINDOW);
                            }
                            Some(DeadlineUpdate::Clear) => {
                                xy_deadline = None;
                            }
                            None => {}
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(n)) => {
                        gestures = GestureTracker::new();
                        xy_deadline = None;
                        warn!("dropped {n} notifications");
                    }
                    Err(broadcast::error::RecvError::Closed) => {
                        return Ok(());
                    }
                }
            }
            _ = tokio::time::sleep_until(xy_deadline.unwrap_or_else(tokio::time::Instant::now)), if xy_deadline.is_some() => {
                xy_deadline = None;
                warn!("rawXY missing for held gesture button — re-diverting");
                for &cid in cfg.gestures.keys() {
                    device.special_key_set_reporting(ControlId(cid), DIVERT_RAW_XY_FLAGS, ControlId(0), 0).await?;
                }
            }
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

/// Handle a notification: execute any mapped action, update gesture state,
/// and report what the caller should do with the rawXY validation deadline.
fn handle_notification(
    device: &hidpp_device::Device,
    report: &LongReport,
    cfg: &Config,
    gestures: &mut GestureTracker,
    input: &mut action::Input,
    emit: &dyn Fn(DaemonEvent),
) -> Option<DeadlineUpdate> {
    let feature_index = report.feature_index();
    let function_id = report.function_id();
    let params = report.params();
    let feature_id = device.feature_id_for_index(feature_index);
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
            let mut arm = false;
            for cid in pressed {
                if cfg.is_gesture_cid(cid) {
                    gestures.button_pressed(cid);
                    arm = true;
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
            if arm {
                Some(DeadlineUpdate::Arm)
            } else if !gestures.is_active() {
                Some(DeadlineUpdate::Clear)
            } else {
                None
            }
        }

        // SpecialKeys v4 — diverted rawXY event (fn=1).
        0x1B04 if function_id.0 == 1 && params.len() >= 4 => {
            let dx = i16::from_be_bytes([params[0], params[1]]);
            let dy = i16::from_be_bytes([params[2], params[3]]);
            gestures.feed_raw_xy(dx, dy);
            Some(DeadlineUpdate::Clear)
        }

        // UnifiedBattery — battery status change (push notification).
        0x1004 if function_id.0 == 0 && params.len() >= 3 => {
            if let Ok(battery) = unified_battery::decode_get_status(report) {
                info!("battery {}%", battery.percentage);
                emit((&battery).into());
            }
            None
        }

        _ => {
            let hex = format_hex(params);
            debug!(
                "unhandled notification: feature=0x{fid:04X} fn={} [{hex}]",
                function_id.0,
            );
            None
        }
    }
}
