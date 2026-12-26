// Preserve the service identity independently of the menu bar client.
#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
#[unsafe(link_section = "__TEXT,__info_plist")]
#[used]
static INFO_PLIST: [u8; include_bytes!("../../../bundle/Daemon.plist").len()] =
    *include_bytes!("../../../bundle/Daemon.plist");

use std::path::PathBuf;

use clap::{Parser, Subcommand};
use hidpp::types::DeviceIndex;
use hidpp_daemon::{config, run_listen_only};
use tracing_subscriber::prelude::*;

#[derive(Parser)]
#[command(
    name = "hidppd",
    version,
    about = "HID++ — Logitech device configurator"
)]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,

    #[arg(long, hide = true)]
    notify_ready: bool,

    /// Config file path.
    #[arg(short, long, global = true)]
    config: Option<PathBuf>,

    /// Log verbosity (set RUST_LOG for fine control).
    #[arg(short, long, global = true, default_value = "info")]
    log_level: String,

    /// Override device index (hex: FF for BLE, 01-06 for receiver slots).
    #[arg(long, global = true)]
    device_index: Option<DeviceIndex>,
}

#[derive(Subcommand)]
enum Command {
    /// Run the per-user device service without a GUI (default).
    #[command(alias = "serve")]
    Run,
    /// Headless mode — log notifications, no UI, no actions.
    Listen,
    /// Validate default mappings and all device profiles without opening hardware.
    CheckConfig,
    /// Print sample config.
    SampleConfig,
}

fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();

    init_logging(&cli.log_level);

    // Panic hook — ensure crashes are logged to the log file and stderr.
    std::panic::set_hook(Box::new(|info| {
        tracing::error!("hidppd crashed: {info}");
        eprintln!("hidppd crashed: {info}");
    }));

    match cli.command.unwrap_or(Command::Run) {
        Command::CheckConfig => {
            let path = cli.config.unwrap_or_else(config::default_config_path);
            let cfg = config::read(&path)?;
            println!(
                "Valid configuration, {} device profiles",
                cfg.device_count()
            );
            Ok(())
        }
        Command::SampleConfig => {
            print!("{}", config::SAMPLE_CONFIG);
            Ok(())
        }
        Command::Listen => {
            let rt = tokio::runtime::Runtime::new()?;
            rt.block_on(run_listen_only(cli.device_index))
        }
        Command::Run => {
            let path = cli.config.unwrap_or_else(config::default_config_path);
            config::create_default(&path)?;
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()?;
            runtime.block_on(async {
                tokio::select! {
                    result = hidpp_daemon::run(&path,cli.device_index, || {
                        if cli.notify_ready {
                            use std::io::Write;
                            std::io::stdout().write_all(b"ready\n")?;
                        }
                        Ok(())
                    }) => result?,
                    result = shutdown_signal() => result?,
                }
                Ok(())
            })
        }
    }
}

async fn shutdown_signal() -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        let mut terminate = signal(SignalKind::terminate())?;
        tokio::select! {
            _ = terminate.recv() => Ok(()),
            result = tokio::signal::ctrl_c() => result,
        }
    }
    #[cfg(not(unix))]
    tokio::signal::ctrl_c().await
}

/// Set up tracing with dual output: stderr + platform log.
///
/// - macOS: stderr + os_log (visible in Console.app / `log show`)
/// - Linux: stderr + log file at `$XDG_STATE_HOME/hidpp/hidppd.log`
fn init_logging(log_level: &str) {
    let env_filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new(log_level));

    let stderr_layer = tracing_subscriber::fmt::layer()
        .with_writer(std::io::stderr)
        .with_target(false)
        .with_level(true);

    #[cfg(target_os = "macos")]
    {
        let oslog_layer = tracing_oslog::OsLogger::new("com.jlevere.hidpp", "default");

        tracing_subscriber::registry()
            .with(env_filter)
            .with(stderr_layer)
            .with(oslog_layer)
            .init();
    }

    #[cfg(not(target_os = "macos"))]
    {
        let home = std::env::var("HOME").unwrap_or_else(|_| ".".into());
        let state_dir =
            std::env::var("XDG_STATE_HOME").unwrap_or_else(|_| format!("{home}/.local/state"));
        let log_path = std::path::Path::new(&state_dir).join("hidpp/hidppd.log");

        if let Some(parent) = log_path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }

        match std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&log_path)
        {
            Ok(file) => {
                let file_layer = tracing_subscriber::fmt::layer()
                    .with_target(false)
                    .with_level(true)
                    .with_ansi(false)
                    .with_writer(std::sync::Mutex::new(file));

                tracing_subscriber::registry()
                    .with(env_filter)
                    .with(stderr_layer)
                    .with(file_layer)
                    .init();
            }
            Err(e) => {
                tracing_subscriber::registry()
                    .with(env_filter)
                    .with(stderr_layer)
                    .init();

                tracing::warn!("could not open log file {}: {e}", log_path.display());
            }
        }
    }
}
