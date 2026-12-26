use hidpp::{feature_id, types::ControlId};
use hidpp_device::{Device, DeviceConfig, DeviceError};
use hidpp_ipc::{ButtonChange, Failure, Operation, Reply, SmartShiftChange, WheelChange};

use crate::{
    DaemonEvent,
    config::Config,
    server::{Request, Session},
};

pub(crate) async fn process(
    device: &Device,
    cfg: &Config,
    session: &Session<'_>,
    mut requests: tokio::sync::mpsc::Receiver<Request>,
) {
    while let Some(request) = requests.recv().await {
        if request.reply.is_closed() {
            continue;
        }
        let result = match validate(cfg, &request.operation) {
            Ok(()) => apply(device, request.operation, session)
                .await
                .map_err(|e| Failure::Device(e.to_string())),
            Err(err) => Err(err),
        };
        let _ = request.reply.send(result);
    }
}

fn validate(cfg: &Config, op: &Operation) -> Result<(), Failure> {
    match op {
        Operation::SetButton(cid, _) if cfg.all_diverted_cids().any(|id| id == cid.0) => {
            Err(Failure::ManagedButton(cid.0))
        }
        Operation::Raw {
            feature,
            function: 3 | 5,
            ..
        } if *feature == feature_id::SPECIAL_KEYS_V4 => Err(Failure::Device(
            "use set button to change reporting while hidppd owns the device".into(),
        )),
        _ => Ok(()),
    }
}

async fn apply(
    device: &Device,
    operation: Operation,
    session: &Session<'_>,
) -> Result<Reply, DeviceError> {
    let reply = match operation {
        Operation::Battery => Reply::Battery(device.battery_status().await?),
        Operation::Dpi => Reply::Dpi(device.dpi_get().await?),
        Operation::SetDpi(value) => Reply::Dpi(device.dpi_set(value).await?),
        Operation::SmartShift => Reply::SmartShift(device.smart_shift_get().await?),
        Operation::SetSmartShift(change) => {
            let mut state = device.smart_shift_get().await?;
            match change {
                SmartShiftChange::Mode(mode) => state.mode = mode,
                SmartShiftChange::AutoDisengage(n) => state.auto_disengage = n,
            }
            Reply::SmartShift(device.smart_shift_set(&state).await?)
        }
        Operation::Wheel => Reply::Wheel(device.hires_wheel_get_mode().await?),
        Operation::SetWheel(change) => {
            let mut mode = device.hires_wheel_get_mode().await?;
            match change {
                WheelChange::HighResolution(value) => mode.high_resolution = value,
                WheelChange::ToggleInversion => mode.inverted = !mode.inverted,
            }
            Reply::Wheel(device.hires_wheel_set_mode(&mode).await?)
        }
        Operation::Host => Reply::Host(device.host_info().await?),
        Operation::HostOs(i) => Reply::HostOs(device.host_os_version(i).await?),
        Operation::FriendlyName => Reply::FriendlyName(device.friendly_name().await?),
        Operation::Wireless => Reply::Wireless(device.wireless_status().await?),
        Operation::Firmware => Reply::Firmware(device.firmware_info().await?),
        Operation::Buttons => Reply::Buttons(device.special_keys_list().await?),
        Operation::Reporting(cid) => Reply::Reporting(device.special_key_reporting(cid).await?),
        Operation::SetButton(cid, change) => {
            let (flags, target) = match change {
                ButtonChange::Default => (2, cid),
                ButtonChange::Divert => (3, ControlId(0)),
                ButtonChange::Remap(target) => (2, target),
            };
            Reply::Reporting(
                device
                    .special_key_set_reporting(cid, flags, target, 0)
                    .await?,
            )
        }
        Operation::Thumbwheel => Reply::Thumbwheel(device.thumbwheel_get_status().await?),
        Operation::Export => Reply::Export(
            device
                .export_config()
                .await?
                .to_toml()
                .map_err(|e| DeviceError::InvalidSetting(e.to_string()))?,
        ),
        Operation::Import(content) => {
            let config = DeviceConfig::from_toml(&content)
                .map_err(|e| DeviceError::InvalidSetting(e.to_string()))?;
            let result = device.import_config(&config).await;
            if config.dpi.is_some() {
                session.publish(DaemonEvent::Dpi(device.dpi_get().await.ok()));
            }
            result?;
            Reply::Applied
        }
        Operation::Raw {
            feature,
            function,
            params,
        } => {
            let response = device.raw_request(feature, function, &params).await?;
            Reply::Raw(response.params().to_vec())
        }
    };
    if let Reply::Battery(battery) = &reply {
        session.publish(battery.into());
    }
    if let Reply::Dpi(dpi) = &reply {
        session.publish(DaemonEvent::Dpi(Some(*dpi)));
    }
    Ok(reply)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn configured_buttons_cannot_be_overwritten_by_another_client() {
        let mut config = Config::default();
        config
            .buttons
            .insert(83, crate::config::Action::Command("test".into()));
        assert_eq!(
            validate(
                &config,
                &Operation::SetButton(ControlId(83), ButtonChange::Default)
            ),
            Err(Failure::ManagedButton(83))
        );
        assert!(
            validate(
                &config,
                &Operation::SetButton(ControlId(84), ButtonChange::Default)
            )
            .is_ok()
        );
        assert!(
            validate(
                &config,
                &Operation::Raw {
                    feature: feature_id::SPECIAL_KEYS_V4,
                    function: 3,
                    params: vec![0, 83]
                }
            )
            .is_err()
        );
    }
}
