mod info;

use clap::{Parser, Subcommand};
use futures::StreamExt;
use hidpp::types::{ControlId, DeviceIndex};
use hidpp_client::{
    ButtonChange, Client, Device, Operation, Reply, Selector, SmartShiftChange, Status, WheelChange,
};
use hidpp_core::DeviceProfile;

#[derive(Parser)]
#[command(name = "hidpp", version, about = "HID++ 2.0 device configuration tool")]
struct Cli {
    #[command(subcommand)]
    command: Command,

    /// Log verbosity (set RUST_LOG for fine control).
    #[arg(short, long, global = true, default_value = "warn")]
    log_level: String,

    /// Select a unique device by index (hex: FF for BLE, 01-06 for receiver slots).
    #[arg(long, global = true)]
    device_index: Option<DeviceIndex>,

    /// Select the device session shown by 'hidpp list' (changes on reconnect).
    #[arg(long, global = true)]
    session: Option<u64>,
}

impl Cli {
    fn target(&self) -> anyhow::Result<Selector> {
        Ok(match (self.session, self.device_index) {
            (Some(_), Some(_)) => anyhow::bail!("choose either --session or --device-index"),
            (Some(id), None) => Selector::Session(id),
            (None, Some(index)) => Selector::Index(index),
            (None, None) => Selector::Auto,
        })
    }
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
    /// Show daemon health and all active devices.
    Status,
    /// Print the current daemon state and subsequent changes.
    Watch,
    /// Reload the daemon configuration and reconnect.
    Reconnect,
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

    let target = cli.target()?;
    match cli.command {
        Command::List => cmd_list().await?,
        Command::Status => print_status(Client::connect().await?.status().await?),
        Command::Watch => {
            let mut updates = Client::subscribe().await?;
            while let Some(status) = updates.next().await {
                print_status(status?);
            }
            anyhow::bail!("hidppd disconnected");
        }
        Command::Reconnect => Client::connect().await?.reconnect().await?,
        Command::Info => info::show(&active(target).await?).await,
        Command::Get { setting } => cmd_get(target, setting).await?,
        Command::Set { setting, value } => cmd_set(target, setting, &value).await?,
        Command::Export => cmd_export(target).await?,
        Command::Import { file } => cmd_import(target, &file).await?,
        Command::Raw {
            feature,
            function,
            params,
        } => cmd_raw(target, &feature, function, &params).await?,
    }

    Ok(())
}

async fn active(target: Selector) -> Result<Device, hidpp_client::Error> {
    Client::connect().await?.select(target).await
}

fn print_status(status: Status) {
    println!(
        "hidppd {} | {}",
        status.version,
        status.config_path.display()
    );
    if status.devices.is_empty() && status.problem.is_none() {
        println!("Searching for a device");
    }
    for d in status.devices {
        print_device(&d);
        if let Some(error) = d.profile_error {
            println!("Profile error: {error}");
        }
        if let Some(percent) = d.battery_pct {
            println!("Battery: {percent}%");
        }
        if let Some(dpi) = d.dpi {
            println!("DPI: {dpi}");
        }
    }
    if let Some(problem) = status.problem {
        println!("Status: {problem:?}");
    }
    if let Some(last) = status.last_action {
        println!("Last: {last}");
    }
}

fn print_device(device: &hidpp_client::DeviceInfo) {
    let unit = device
        .unit_id
        .map_or_else(|| "unavailable".to_owned(), |id| format!("{id:08X}"));
    let profile = if device.has_profile {
        "device"
    } else {
        "default"
    };
    println!(
        "{} (0x{:02X})  unit {unit}  profile {profile}  --session {}",
        device.name, device.index.0, device.session
    );
}

async fn cmd_list() -> anyhow::Result<()> {
    let client = Client::connect().await?;
    let status = client.status().await?;
    for device in &status.devices {
        print_device(device);
    }
    if !status.devices.is_empty() {
        return Ok(());
    }
    let devices = client.interfaces().await?;

    if devices.is_empty() {
        println!("No HID++ devices found.");
        return Ok(());
    }

    println!("Detected interfaces (no active sessions):");
    for dev in &devices {
        let name = dev.name.as_deref().unwrap_or("Unknown");
        println!("{:04X}:{:04X}  {}", dev.vendor_id, dev.product_id, name,);
    }

    Ok(())
}

async fn cmd_get(target: Selector, setting: GetSetting) -> anyhow::Result<()> {
    let device = active(target).await?;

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
                let name = DeviceProfile::by_pid(&format!("{:04x}", device.info().product_id))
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

fn change(setting: SetSetting, value: &str) -> anyhow::Result<Operation> {
    use hidpp::features::smart_shift::WheelMode;
    Ok(match setting {
        SetSetting::Dpi => Operation::SetDpi(value.parse()?),
        SetSetting::Smartshift => Operation::SetSmartShift(match value {
            "free" | "freespin" => SmartShiftChange::Mode(WheelMode::FreeScroll),
            "ratchet" => SmartShiftChange::Mode(WheelMode::Ratchet),
            _ => SmartShiftChange::AutoDisengage(value.parse()?),
        }),
        SetSetting::Wheel => Operation::SetWheel(match value {
            "hires" => WheelChange::HighResolution(true),
            "lowres" => WheelChange::HighResolution(false),
            "invert" => WheelChange::ToggleInversion,
            _ => anyhow::bail!("wheel values: hires, lowres, invert"),
        }),
        SetSetting::Button => {
            let parts: Vec<_> = value.split(':').collect();
            let (cid, action) = match parts.as_slice() {
                [cid] | [cid, "default" | "undivert" | "undivide"] => (cid, ButtonChange::Default),
                [cid, "divert"] => (cid, ButtonChange::Divert),
                [cid, "remap", dest] => (cid, ButtonChange::Remap(ControlId(dest.parse()?))),
                _ => anyhow::bail!("button actions: CID:divert, CID:default, CID:remap:TARGET"),
            };
            Operation::SetButton(ControlId(cid.parse()?), action)
        }
    })
}

async fn cmd_set(target: Selector, setting: SetSetting, value: &str) -> anyhow::Result<()> {
    let operation = change(setting, value)?;
    let remap = matches!(operation, Operation::SetButton(_, ButtonChange::Remap(_)));
    match active(target).await?.execute(operation).await? {
        Reply::Dpi(applied) => println!("DPI set to {applied}"),
        Reply::SmartShift(s) => println!(
            "SmartShift: {:?}, auto_disengage={}, torque={}",
            s.mode, s.auto_disengage, s.tunable_torque
        ),
        Reply::Wheel(m) => println!("Wheel: hires={} inverted={}", m.high_resolution, m.inverted),
        Reply::Reporting(r) if remap => {
            println!("CID {}: remapped to CID {}", r.cid.0, r.remapped_cid.0)
        }
        Reply::Reporting(r) => println!("CID {}: diverted={}", r.cid.0, r.is_diverted()),
        _ => anyhow::bail!("unexpected response to set"),
    }
    Ok(())
}

async fn cmd_export(target: Selector) -> anyhow::Result<()> {
    print!("{}", active(target).await?.export_config().await?);
    Ok(())
}

async fn cmd_import(target: Selector, file: &str) -> anyhow::Result<()> {
    let toml_str = if file == "-" {
        use std::io::Read;
        let mut buf = String::new();
        std::io::stdin().read_to_string(&mut buf)?;
        buf
    } else {
        std::fs::read_to_string(file)?
    };

    hidpp_core::DeviceConfig::from_toml(&toml_str)?;
    let reply = active(target)
        .await?
        .execute(Operation::Import(toml_str))
        .await?;
    anyhow::ensure!(
        matches!(reply, Reply::Applied),
        "unexpected import response"
    );
    println!("Config applied.");
    Ok(())
}

async fn cmd_raw(
    target: Selector,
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
    let device = active(target).await?;
    let Reply::Raw(resp) = device
        .execute(Operation::Raw {
            feature,
            function,
            params,
        })
        .await?
    else {
        anyhow::bail!("unexpected raw response");
    };

    let name = hidpp::feature_id::feature_name(feature).unwrap_or("?");
    println!("Feature: {} ({name}), Function: {function}", feature);
    print!("Response:");
    for b in resp {
        print!(" {b:02X}");
    }
    println!();

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn button_changes_are_typed_before_connecting() {
        assert!(matches!(
            change(SetSetting::Button, "83:remap:86"),
            Ok(Operation::SetButton(
                ControlId(83),
                ButtonChange::Remap(ControlId(86))
            ))
        ));
        assert!(change(SetSetting::Button, "83:remap").is_err());
        assert!(change(SetSetting::Button, "83:default:86").is_err());
    }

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
    fn session_selector_cannot_be_combined_with_an_index() -> Result<(), clap::Error> {
        assert_eq!(
            Cli::try_parse_from(["hidpp", "info", "--session", "12"])?.session,
            Some(12)
        );
        assert!(
            Cli::try_parse_from(["hidpp", "--device-index", "ff", "info", "--session", "12"])?
                .target()
                .is_err()
        );
        Ok(())
    }

    #[test]
    fn rejects_invalid_commands_before_opening_hardware() {
        assert!(Cli::try_parse_from(["hidpp", "raw", "0x2110", "16"]).is_err());
        assert!(Cli::try_parse_from(["hidpp", "set", "unknown", "0"]).is_err());
        assert!(Cli::try_parse_from(["hidpp", "--device-index", "100", "list"]).is_err());
    }
}
