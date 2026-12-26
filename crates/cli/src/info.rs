use hidpp_client::Device;
use hidpp_core::DeviceProfile;

pub(super) async fn show(device: &Device) {
    println!("Device:   {}", device.info().name);
    if let Some(id) = device.info().unit_id {
        println!("Unit ID:  {id:08X}");
    }
    if let Some(dtype) = device.info().kind {
        println!("Type:     {dtype:?}");
    }
    let (major, minor) = device.info().protocol;
    println!("Protocol: HID++ {major}.{minor}");
    println!("Features: {}", device.info().features.len());
    println!();

    // Print features table.
    for feature in &device.info().features {
        let name = hidpp::feature_id::feature_name(feature.id).unwrap_or("-");
        let flags = if feature
            .flags
            .contains(hidpp::types::FeatureFlags::ENGINEERING_HIDDEN)
        {
            " [hidden]"
        } else {
            ""
        };
        println!(
            "  [{:02X}] {:<8} {:<30} v{}{flags}",
            feature.index.0,
            format!("{}", feature.id),
            name,
            feature.version,
        );
    }
    println!();

    // Print current settings.
    if device.supports(hidpp::feature_id::UNIFIED_BATTERY) {
        match device.battery_status().await {
            Ok(s) => println!(
                "Battery:     {}% ({:?}, {:?})",
                s.percentage, s.level, s.charging
            ),
            Err(e) => println!("Battery:     error ({e})"),
        }
    }

    if device.supports(hidpp::feature_id::ADJUSTABLE_DPI) {
        match device.dpi_get().await {
            Ok(dpi) => println!("DPI:         {dpi}"),
            Err(e) => println!("DPI:         error ({e})"),
        }
    }

    if device.supports(hidpp::feature_id::SMART_SHIFT)
        || device.supports(hidpp::feature_id::SMART_SHIFT_TUNABLE_TORQUE)
    {
        match device.smart_shift_get().await {
            Ok(s) => println!(
                "SmartShift:  {:?} (auto_disengage={}, torque={})",
                s.mode, s.auto_disengage, s.tunable_torque,
            ),
            Err(e) => println!("SmartShift:  error ({e})"),
        }
    }

    if device.supports(hidpp::feature_id::HIRES_WHEEL) {
        match device.hires_wheel_get_mode().await {
            Ok(m) => println!(
                "Wheel:       hires={}, inverted={}",
                m.high_resolution, m.inverted,
            ),
            Err(e) => println!("Wheel:       error ({e})"),
        }
    }

    if device.supports(hidpp::feature_id::THUMBWHEEL) {
        match device.thumbwheel_get_status().await {
            Ok(s) => println!(
                "Thumbwheel:  {:?}, inverted={}",
                s.reporting_mode, s.inverted,
            ),
            Err(e) => println!("Thumbwheel:  error ({e})"),
        }
    }

    if device.supports(hidpp::feature_id::DEVICE_FRIENDLY_NAME) {
        match device.friendly_name().await {
            Ok(name) => println!("BT Name:     {name}"),
            Err(e) => println!("BT Name:     error ({e})"),
        }
    }

    if device.supports(hidpp::feature_id::CHANGE_HOST) {
        match device.host_info().await {
            Ok(h) => {
                println!(
                    "Easy-Switch: host {} of {}",
                    h.current_host + 1,
                    h.num_hosts
                );
                // Show OS for each host slot.
                if device.supports(hidpp::feature_id::HOSTS_INFOS) {
                    for i in 0..h.num_hosts {
                        if let Ok(os) = device.host_os_version(i).await {
                            let marker = if i == h.current_host { "→" } else { " " };
                            println!(
                                "  {marker} Slot {}: {:?} v{}.{}",
                                i + 1,
                                os.os_type,
                                os.version_major,
                                os.version_minor,
                            );
                        }
                    }
                }
            }
            Err(e) => println!("Easy-Switch: error ({e})"),
        }
    }

    if device.supports(hidpp::feature_id::WIRELESS_STATUS) {
        match device.wireless_status().await {
            Ok(ws) => println!("Wireless:    {:?}", ws.status),
            Err(e) => println!("Wireless:    error ({e})"),
        }
    }

    if device.supports(hidpp::feature_id::FIRMWARE_INFO) {
        match device.firmware_info().await {
            Ok(entities) => {
                for e in &entities {
                    println!(
                        "Firmware:    {} {:?} v{:02X}.{:02X} build {}",
                        e.name, e.entity_type, e.version_major, e.version_minor, e.build,
                    );
                }
            }
            Err(e) => println!("Firmware:    error ({e})"),
        }
    }

    if device.supports(hidpp::feature_id::SPECIAL_KEYS_V4) {
        match device.special_keys_list().await {
            Ok(controls) => {
                println!("Buttons:     {} remappable", controls.len());
                for c in &controls {
                    let name = DeviceProfile::by_pid(&format!("{:04x}", device.info().product_id))
                        .and_then(|p| p.button_name(c.cid.0))
                        .unwrap_or("?");
                    let flags = if c.is_divertable() { "divertable" } else { "" };
                    println!(
                        "  CID {:>3} (0x{:04X}) → TID {:>3}  {:<15} {}",
                        c.cid.0, c.cid.0, c.tid.0, name, flags,
                    );
                }
            }
            Err(e) => println!("Buttons:     error ({e})"),
        }
    }
}
