mod info;

use clap::{Parser, Subcommand};
use hidpp::types::{ControlId, DeviceIndex};
use hidpp_device::{Device, DeviceProfile};
use hidpp_transport::native::NativeEnumerator;

#[derive(Parser)]
#[command(name = "hidpp", version, about = "HID++ 2.0 device configuration tool")]
struct Cli {
    #[command(subcommand)]
    command: Command,

    /// Log verbosity (set RUST_LOG for fine control).
    #[arg(short, long, global = true, default_value = "warn")]
    log_level: String,

    /// Override device index (hex: FF for BLE, 01-06 for receiver slots).
    /// Auto-detected if not specified.
    #[arg(long, global = true)]
    device_index: Option<DeviceIndex>,
}

#[derive(Clone, clap::ValueEnum)]
enum GetSetting {
    Battery,
    Dpi,
    Smartshift,
    Wheel,
    Thumbwheel,
    Host,
    #[value(alias = "fw")]
    Firmware,
    Buttons,
}

#[derive(Clone, clap::ValueEnum)]
enum SetSetting {
    Dpi,
    Smartshift,
    Wheel,
    Button,
}

#[derive(Subcommand)]
enum Command {
    /// List connected HID++ devices.
    List,
    /// Show device info, features, and current settings.
    Info,
    /// Get a device setting.
    Get { setting: GetSetting },
    /// Set a device setting.
    Set {
        setting: SetSetting,
        /// Value to set.
        value: String,
    },
    /// Export device config to TOML (stdout).
    Export,
    /// Import device config from TOML file.
    Import {
        /// Path to TOML config file (or - for stdin).
        file: String,
    },
    /// Send a raw HID++ request (for experimentation).
    Raw {
        /// Feature ID in hex (e.g., 0x2110).
        feature: String,
        /// Function ID (0-15).
        #[arg(value_parser = clap::value_parser!(u8).range(0..=15))]
        function: u8,
        /// Parameter bytes in hex (e.g., "01 32 53").
        #[arg(default_value = "")]
        params: String,
    },
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();

    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new(&cli.log_level)),
        )
        .with_writer(std::io::stderr)
        .with_target(false)
        .with_level(true)
        .init();

    let idx = cli.device_index;
    match cli.command {
        Command::List => cmd_list().await?,
        Command::Info => info::show(&Device::open_first(idx).await?).await,
        Command::Get { setting } => cmd_get(idx, setting).await?,
        Command::Set { setting, value } => cmd_set(idx, setting, &value).await?,
        Command::Export => cmd_export(idx).await?,
        Command::Import { file } => cmd_import(idx, &file).await?,
        Command::Raw {
            feature,
            function,
            params,
        } => cmd_raw(idx, &feature, function, &params).await?,
    }

    Ok(())
}

async fn cmd_list() -> anyhow::Result<()> {
    let enumerator = NativeEnumerator::discover().await?;
    let devices = enumerator.enumerate();

    if devices.is_empty() {
        println!("No HID++ devices found.");
        return Ok(());
    }

    for dev in &devices {
        let name = dev.name.as_deref().unwrap_or("Unknown");
        println!("{:04X}:{:04X}  {}", dev.vendor_id, dev.product_id, name,);
    }

    Ok(())
}

async fn cmd_get(idx: Option<DeviceIndex>, setting: GetSetting) -> anyhow::Result<()> {
    let device = Device::open_first(idx).await?;

    match setting {
        GetSetting::Battery => {
            let s = device.battery_status().await?;
            println!(
                "{}% | {:?} | {:?} | external_power={}",
                s.percentage, s.level, s.charging, s.external_power
            );
        }
        GetSetting::Dpi => {
            println!("{}", device.dpi_get().await?);
        }
        GetSetting::Smartshift => {
            let s = device.smart_shift_get().await?;
            println!(
                "mode={:?} auto_disengage={} torque={}",
                s.mode, s.auto_disengage, s.tunable_torque
            );
        }
        GetSetting::Wheel => {
            let m = device.hires_wheel_get_mode().await?;
            println!(
                "hires={} inverted={} diverted={}",
                m.high_resolution, m.inverted, m.diverted
            );
        }
        GetSetting::Thumbwheel => {
            let s = device.thumbwheel_get_status().await?;
            println!(
                "mode={:?} inverted={} diverted={}",
                s.reporting_mode, s.inverted, s.diverted
            );
        }
        GetSetting::Host => {
            let h = device.host_info().await?;
            println!("host {} of {}", h.current_host + 1, h.num_hosts);
        }
        GetSetting::Firmware => {
            let entities = device.firmware_info().await?;
            for e in &entities {
                println!(
                    "{:?} {} v{:02X}.{:02X} build {}",
                    e.entity_type, e.name, e.version_major, e.version_minor, e.build,
                );
            }
        }
        GetSetting::Buttons => {
            let controls = device.special_keys_list().await?;
            for c in &controls {
                let name = DeviceProfile::by_pid(&format!("{:04x}", device.product_id()))
                    .and_then(|p| p.button_name(c.cid.0))
                    .unwrap_or("?");
                // Also read current reporting state.
                let reporting = device.special_key_reporting(c.cid).await;
                let status = match &reporting {
                    Ok(r) => {
                        let mut parts = vec![];
                        if r.is_diverted() {
                            parts.push("diverted");
                        }
                        if r.raw_xy_enabled() {
                            parts.push("rawXY");
                        }
                        if r.persist_enabled() {
                            parts.push("persist");
                        }
                        if r.remapped_cid != c.cid && r.remapped_cid != ControlId(0) {
                            parts.push("remapped");
                        }
                        if parts.is_empty() {
                            "default".to_string()
                        } else {
                            parts.join("+")
                        }
                    }
                    Err(_) => "?".to_string(),
                };
                println!(
                    "CID {:>3} (0x{:04X}) → TID {:>3}  {:<15} [{}]  caps: divert={} persist={}",
                    c.cid.0,
                    c.cid.0,
                    c.tid.0,
                    name,
                    status,
                    c.is_divertable(),
                    c.is_persistently_divertable(),
                );
            }
        }
    }

    Ok(())
}

async fn cmd_set(idx: Option<DeviceIndex>, setting: SetSetting, value: &str) -> anyhow::Result<()> {
    let device = Device::open_first(idx).await?;

    match setting {
        SetSetting::Dpi => {
            let dpi: u16 = value.parse()?;
            let applied = device.dpi_set(dpi).await?;
            println!("DPI set to {applied}");
        }
        SetSetting::Smartshift => {
            let mut state = device.smart_shift_get().await?;
            match value {
                "free" | "freespin" => {
                    state.mode = hidpp::features::smart_shift::WheelMode::FreeScroll
                }
                "ratchet" => state.mode = hidpp::features::smart_shift::WheelMode::Ratchet,
                v => {
                    state.auto_disengage = v.parse()?;
                }
            }
            let applied = device.smart_shift_set(&state).await?;
            println!(
                "SmartShift: {:?}, auto_disengage={}, torque={}",
                applied.mode, applied.auto_disengage, applied.tunable_torque,
            );
        }
        SetSetting::Button => {
            // Format: "CID:action" e.g. "82:divert" or "195:remap:82" or "82:default"
            let parts: Vec<&str> = value.split(':').collect();
            let cid: u16 = parts
                .first()
                .ok_or_else(|| anyhow::anyhow!("usage: button CID:action"))?
                .parse()?;
            let action = parts.get(1).copied().unwrap_or("default");

            match action {
                "divert" => {
                    let result = device
                        .special_key_set_reporting(ControlId(cid), 0x03, ControlId(0), 0)
                        .await?;
                    println!("CID {cid}: diverted={}", result.is_diverted());
                }
                "undivert" | "undivide" | "default" => {
                    let result = device
                        .special_key_set_reporting(ControlId(cid), 0x02, ControlId(cid), 0)
                        .await?;
                    println!("CID {cid}: diverted={}", result.is_diverted());
                }
                "remap" => {
                    let target: u16 = parts
                        .get(2)
                        .ok_or_else(|| anyhow::anyhow!("usage: button CID:remap:TARGET_CID"))?
                        .parse()?;
                    let result = device
                        .special_key_set_reporting(ControlId(cid), 0x02, ControlId(target), 0)
                        .await?;
                    println!("CID {cid}: remapped to CID {}", result.remapped_cid.0);
                }
                _ => anyhow::bail!("button actions: divert, default, remap:CID"),
            }
        }
        SetSetting::Wheel => {
            let mut mode = device.hires_wheel_get_mode().await?;
            match value {
                "hires" => mode.high_resolution = true,
                "lowres" => mode.high_resolution = false,
                "invert" => mode.inverted = !mode.inverted,
                _ => anyhow::bail!("wheel values: hires, lowres, invert"),
            }
            let applied = device.hires_wheel_set_mode(&mode).await?;
            println!(
                "Wheel: hires={} inverted={}",
                applied.high_resolution, applied.inverted
            );
        }
    }

    Ok(())
}

async fn cmd_export(idx: Option<DeviceIndex>) -> anyhow::Result<()> {
    let device = Device::open_first(idx).await?;
    let config = device.export_config().await?;
    let toml_str = config
        .to_toml()
        .map_err(|e| anyhow::anyhow!("TOML serialize error: {e}"))?;
    print!("{toml_str}");
    Ok(())
}

async fn cmd_import(idx: Option<DeviceIndex>, file: &str) -> anyhow::Result<()> {
    let toml_str = if file == "-" {
        use std::io::Read;
        let mut buf = String::new();
        std::io::stdin().read_to_string(&mut buf)?;
        buf
    } else {
        std::fs::read_to_string(file)?
    };

    let config = hidpp_device::DeviceConfig::from_toml(&toml_str)
        .map_err(|e| anyhow::anyhow!("TOML parse error: {e}"))?;

    let device = Device::open_first(idx).await?;
    device.import_config(&config).await?;
    println!("Config applied.");
    Ok(())
}

async fn cmd_raw(
    idx: Option<DeviceIndex>,
    feature_hex: &str,
    function: u8,
    params_hex: &str,
) -> anyhow::Result<()> {
    let feature_id = u16::from_str_radix(
        feature_hex
            .trim_start_matches("0x")
            .trim_start_matches("0X"),
        16,
    )?;
    let feature = hidpp::types::FeatureId(feature_id);

    let params: Vec<u8> = if params_hex.is_empty() {
        vec![]
    } else {
        params_hex
            .split_whitespace()
            .map(|s| u8::from_str_radix(s.trim_start_matches("0x").trim_start_matches("0X"), 16))
            .collect::<Result<Vec<_>, _>>()?
    };

    anyhow::ensure!(
        params.len() <= 16,
        "raw request accepts at most 16 parameter bytes"
    );
    let device = Device::open_first(idx).await?;
    let resp = device.raw_request(feature, function, &params).await?;

    let name = hidpp::feature_id::feature_name(feature).unwrap_or("?");
    println!("Feature: {} ({name}), Function: {function}", feature);
    print!("Response:");
    for b in resp.params() {
        print!(" {b:02X}");
    }
    println!();

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_legacy_firmware_alias_and_hex_index() -> Result<(), clap::Error> {
        let cli = Cli::try_parse_from(["hidpp", "get", "fw", "--device-index", "FF"])?;
        assert_eq!(cli.device_index, Some(DeviceIndex(0xff)));
        assert!(matches!(
            cli.command,
            Command::Get {
                setting: GetSetting::Firmware
            }
        ));
        Ok(())
    }

    #[test]
    fn rejects_invalid_commands_before_opening_hardware() {
        assert!(Cli::try_parse_from(["hidpp", "raw", "0x2110", "16"]).is_err());
        assert!(Cli::try_parse_from(["hidpp", "set", "unknown", "0"]).is_err());
        assert!(Cli::try_parse_from(["hidpp", "--device-index", "100", "list"]).is_err());
    }
}
