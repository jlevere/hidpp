use hidpp::{
    feature_id,
    features::{hires_wheel, smart_shift},
};
use hidpp_device::{Device, DeviceError};

use crate::config::{Profile, ShiftMode, SmartShift, Wheel};

impl Wheel {
    fn update(&self, current: &hires_wheel::WheelMode) -> Option<hires_wheel::WheelMode> {
        let mut target = current.clone();
        if let Some(inverted) = self.inverted {
            target.inverted = inverted;
        }
        if let Some(high_resolution) = self.high_resolution {
            target.high_resolution = high_resolution;
        }
        (target != *current).then_some(target)
    }
}

impl SmartShift {
    fn update(
        &self,
        current: &smart_shift::SmartShiftState,
    ) -> Option<smart_shift::SmartShiftState> {
        let mut target = current.clone();
        if let Some(mode) = &self.mode {
            target.mode = match mode {
                ShiftMode::Ratchet => smart_shift::WheelMode::Ratchet,
                ShiftMode::Freespin => smart_shift::WheelMode::FreeScroll,
            };
        }
        if let Some(auto) = self.auto_disengage {
            target.auto_disengage = auto;
        }
        if let Some(torque) = self.torque {
            target.tunable_torque = torque;
        }
        (target != *current).then_some(target)
    }
}

pub(crate) async fn apply(
    device: &Device,
    profile: &Profile,
    dpi: &mut Option<u16>,
) -> Result<(), DeviceError> {
    // Read all requested settings before making changes. Leave unconfigured
    // fields and unchanged values alone, including across receiver wakes.
    if device.supports(feature_id::ADJUSTABLE_DPI) || profile.dpi.is_some() {
        match device.dpi_get().await {
            Ok(value) => *dpi = Some(value),
            Err(error) if profile.dpi.is_some() => return Err(error),
            Err(_) => {}
        }
    }
    let wheel = if let Some(wheel) = &profile.wheel {
        wheel.update(&device.hires_wheel_get_mode().await?)
    } else {
        None
    };
    let shift = if let Some(shift) = &profile.smartshift {
        if shift.torque.is_some() && !device.supports(feature_id::SMART_SHIFT_TUNABLE_TORQUE) {
            return Err(DeviceError::FeatureNotSupported(
                feature_id::SMART_SHIFT_TUNABLE_TORQUE,
            ));
        }
        shift.update(&device.smart_shift_get().await?)
    } else {
        None
    };

    if let Some(value) = profile.dpi
        && Some(value) != *dpi
    {
        let applied = device.dpi_set(value).await?;
        *dpi = Some(applied);
        if applied != value {
            return Err(DeviceError::InvalidSetting(format!(
                "requested {value} DPI, device applied {applied}"
            )));
        }
    }
    if let Some(mode) = wheel {
        device.hires_wheel_set_mode(&mode).await?;
    }
    if let Some(mode) = shift {
        device.smart_shift_set(&mode).await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn changes_only_requested_settings_and_skips_matching_values() -> anyhow::Result<()> {
        let shift: SmartShift = toml::from_str("mode = 'freespin'")?;
        let original = smart_shift::SmartShiftState {
            mode: smart_shift::WheelMode::Ratchet,
            auto_disengage: 55,
            tunable_torque: 20,
        };
        let target = shift
            .update(&original)
            .ok_or_else(|| anyhow::anyhow!("missing change"))?;
        assert_eq!(target.auto_disengage, 55);
        assert_eq!(target.tunable_torque, 20);
        assert_eq!(target.mode, smart_shift::WheelMode::FreeScroll);
        assert_eq!(shift.update(&target), None);
        let wheel: Wheel = toml::from_str("inverted = true")?;
        let original = hires_wheel::WheelMode {
            diverted: true,
            high_resolution: true,
            inverted: false,
            analytics: true,
            priority: 2,
            rate: 1,
        };
        let expected = hires_wheel::WheelMode {
            inverted: true,
            ..original.clone()
        };
        assert_eq!(wheel.update(&expected), None);
        assert_eq!(wheel.update(&original), Some(expected));
        Ok(())
    }
}
