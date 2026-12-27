mod auth;
mod dbus_bridge;
mod holds;
mod hotkey;
mod server;
mod socket;
#[cfg(test)]
mod test_bus;
mod watchdog;

use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use clap::{Parser, ValueEnum};
use powerchord_core::process::effective_uid;
use powerchord_core::{
    CoreError, FanRestoreOutcome, HardwareBackend, LinuxStandardBackend, MockNitro16Backend,
    PowerChordConfig,
};
use powerchord_ipc::{default_daemon_socket_path, IpcRequest, IpcResponse};
use tokio::sync::OwnedMutexGuard;
use tracing::{error, info, warn};

use crate::auth::{Authorizer, SystemSessions};
use crate::server::{Daemon, Limits, SharedBackend};
use crate::watchdog::{control_loop, Watchdog};

#[derive(Debug, Clone, Copy, ValueEnum)]
enum BackendArg {
    Auto,
    Linux,
    Mock,
}

#[derive(Debug, Parser)]
#[command(name = "powerchordd", about = "PowerChord background control daemon")]
struct Args {
    /// Hardware backend selection (`auto`, `linux`, or `mock`).
    #[arg(long, value_enum, default_value_t = BackendArg::Auto)]
    backend: BackendArg,

    /// Shortcut for `--backend mock`.
    #[arg(long, default_value_t = false)]
    mock: bool,

    /// Run Linux backend in read-only mode (no sysfs/NVML writes).
    #[arg(long, default_value_t = false)]
    read_only: bool,

    /// Disable the UPower.PowerProfiles D-Bus bridge.
    #[arg(long, default_value_t = false)]
    no_dbus: bool,

    /// Bind D-Bus bridge to the Session Bus instead of System Bus (useful for testing).
    #[arg(long, default_value_t = false)]
    dbus_session: bool,

    /// Override Unix Domain Socket path.
    #[arg(long)]
    socket: Option<PathBuf>,

    /// Override TOML configuration file path.
    #[arg(long)]
    config: Option<PathBuf>,

    /// Return the fans to firmware control and exit. For recovery after a crashed daemon. Does
    /// nothing on machines without a supported fan interface.
    #[arg(long, default_value_t = false, conflicts_with_all = ["mock", "read_only", "backend"])]
    restore_firmware_fans: bool,
}

fn apply_request(backend: &mut dyn HardwareBackend, request: IpcRequest) -> IpcResponse {
    let result = match request {
        IpcRequest::GetSnapshot => Ok(()),
        IpcRequest::SetChord { chord } => backend.set_chord(chord),
        IpcRequest::SetFanMode { mode } => backend.set_fan_mode(mode),
        IpcRequest::SetDgpuTgpLimit { watts } => backend.set_dgpu_tgp_limit(watts),
        IpcRequest::UpdateChordProfile { profile } => backend.update_chord_profile(profile),
        IpcRequest::SetFanCurves {
            chord,
            cpu_curve,
            gpu_curve,
        } => backend.set_fan_curves(chord, cpu_curve, gpu_curve),
        IpcRequest::SetBatteryChargeLimit80 { enabled } => {
            backend.set_battery_charge_limit_80(enabled)
        }
        IpcRequest::SetAutomation { automation } => backend.set_automation(automation),
        IpcRequest::SetKeyboard { keyboard } => backend.set_keyboard(keyboard),
        IpcRequest::SetUsbOffCharging { mode } => backend.set_usb_off_charging(mode),
        IpcRequest::SetLcdOverdrive { enabled } => backend.set_lcd_overdrive(enabled),
        IpcRequest::SetBootSound { enabled } => backend.set_boot_sound(enabled),
        IpcRequest::SetTheme { theme } => backend.set_theme(theme),
        IpcRequest::ReleaseDgpuProcess { pid, start_time } => backend
            .confirm_dgpu_process(pid, start_time)
            .and_then(|()| backend.release_dgpu_process(pid)),
        IpcRequest::ResetGpuClocks => backend.reset_gpu_clocks(),
        IpcRequest::SetSimHdmi { connected } => backend.set_sim_hdmi(connected),
        IpcRequest::SetSimDiscordHog { enabled } => backend.set_sim_discord_hog(enabled),
        IpcRequest::SetSimAcPower { on_ac } => backend.set_sim_ac_power(on_ac),
        IpcRequest::SetSimWorkload { workload } => backend.set_sim_workload(workload),
        IpcRequest::ReportDisplay { report } => backend.report_display(report),
    };

    respond(backend, result)
}

fn respond(backend: &dyn HardwareBackend, result: Result<(), CoreError>) -> IpcResponse {
    match result {
        Ok(()) => IpcResponse::Ok {
            snapshot: Box::new(backend.snapshot()),
        },
        Err(err) => IpcResponse::Error {
            message: err.to_string(),
        },
    }
}

/// `--restore-firmware-fans`: independent of configuration, socket and running services.
fn restore_fans_and_exit() -> ExitCode {
    for attempt in 1..=5 {
        match powerchord_core::restore_firmware_fans(Path::new("/sys")) {
            Ok(FanRestoreOutcome::NoInterface) => {
                info!("no supported fan interface, nothing to restore");
                return ExitCode::SUCCESS;
            }
            Ok(FanRestoreOutcome::Restored { provider }) => {
                info!(provider, "fans returned to firmware control");
                return ExitCode::SUCCESS;
            }
            Err(err) => {
                error!(attempt, "failed to return fans to firmware control: {err}");
                std::thread::sleep(Duration::from_millis(200));
            }
        }
    }
    ExitCode::FAILURE
}

/// Restores hardware state while this process still owns the backend, so that the result does not
/// depend on which task drops the last reference. Returns whether that succeeded.
///
/// The backend stays locked from the first attempt on. Clients that are still connected could
/// otherwise change the hardware again before the process is gone.
async fn shut_down_backend(
    backend: SharedBackend,
) -> (bool, OwnedMutexGuard<Box<dyn HardwareBackend>>) {
    let mut backend = backend.lock_owned().await;
    for attempt in 1..=5 {
        match backend.shutdown() {
            Ok(()) => {
                let sensors = backend.snapshot().telemetry.sensors;
                let fans = sensors.map(|s| s.fan_control.state);
                info!(?fans, "backend shut down");
                return (true, backend);
            }
            Err(err) => error!(attempt, "failed to restore hardware state: {err}"),
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    (false, backend)
}

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let terminate = async {
        if let Ok(mut sig) =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            sig.recv().await;
        }
    };
    // A closed terminal must not leave manual fan speeds behind.
    #[cfg(unix)]
    let hangup = async {
        if let Ok(mut sig) = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::hangup())
        {
            sig.recv().await;
        }
    };
    #[cfg(not(unix))]
    let (terminate, hangup) = (std::future::pending::<()>(), std::future::pending::<()>());

    tokio::select! {
        _ = ctrl_c => {},
        _ = terminate => {},
        _ = hangup => {},
    }
}

#[tokio::main]
async fn main() -> Result<ExitCode, Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();

    let args = Args::parse();
    if args.restore_firmware_fans {
        return Ok(restore_fans_and_exit());
    }
    let socket_path = args.socket.unwrap_or_else(default_daemon_socket_path);
    let config_path = args
        .config
        .unwrap_or_else(PowerChordConfig::default_config_path);

    let uid = effective_uid();
    // Before the backend, which applies the saved profile to the hardware on creation.
    // Every desktop user may connect to the root daemon; `auth` decides what they may do.
    let socket_mode = if uid == 0 { 0o666 } else { 0o600 };
    let (listener, _socket_guard) = socket::bind(&socket_path, socket_mode)?;
    let listener = tokio::net::UnixListener::from_std(listener)?;
    let selected_backend = if args.mock {
        BackendArg::Mock
    } else {
        args.backend
    };

    let (backend_box, mode_label): (Box<dyn HardwareBackend>, &'static str) = match selected_backend
    {
        BackendArg::Mock => (
            Box::new(MockNitro16Backend::new(Some(config_path.clone()))),
            "mock",
        ),
        BackendArg::Linux => {
            if uid != 0 && !args.read_only {
                warn!("root yetkisi yok; LinuxStandardBackend otomatik salt-okunur modda başlatılıyor");
            }
            (
                Box::new(LinuxStandardBackend::new(
                    Some(config_path.clone()),
                    args.read_only,
                )),
                "linux",
            )
        }
        BackendArg::Auto => {
            if PathBuf::from("/sys/class/power_supply").exists() {
                if uid != 0 && !args.read_only {
                    warn!("root yetkisi yok; LinuxStandardBackend otomatik salt-okunur modda başlatılıyor");
                }
                (
                    Box::new(LinuxStandardBackend::new(
                        Some(config_path.clone()),
                        args.read_only,
                    )),
                    "linux",
                )
            } else {
                (
                    Box::new(MockNitro16Backend::new(Some(config_path.clone()))),
                    "mock",
                )
            }
        }
    };

    let sessions = Box::new(SystemSessions::new());
    let daemon = Daemon::new(backend_box, Authorizer::new(uid, sessions), Limits::default());

    info!(
        backend = mode_label,
        read_only = args.read_only || (mode_label == "linux" && uid != 0),
        socket = %socket_path.display(),
        config = %config_path.display(),
        "powerchordd started"
    );

    let mut ticker = tokio::spawn(control_loop(Arc::clone(&daemon), Watchdog::from_env()));
    let is_read_only = args.read_only || (mode_label == "linux" && uid != 0);
    let hotkey = if mode_label == "linux" && !is_read_only {
        Some(tokio::spawn(hotkey::run_mode_key_listener(Arc::clone(&daemon))))
    } else {
        None
    };

    // In the background, because the bus can take long to answer. The handle also keeps the D-Bus
    // connection alive for the lifetime of the daemon.
    let bridge = if !args.no_dbus && (uid == 0 || args.dbus_session) {
        let bridge = dbus_bridge::start_dbus_bridge(Arc::clone(&daemon), args.dbus_session);
        Some(tokio::spawn(bridge))
    } else {
        if !args.no_dbus {
            info!("root olmadığı için System D-Bus köprüsü atlandı (--dbus-session ile test edilebilir)");
        }
        None
    };

    let mut exit_code = ExitCode::SUCCESS;
    tokio::select! {
        // The signal handlers are installed before the first request is served.
        biased;
        () = shutdown_signal() => info!("shutdown signal received, stopping powerchordd"),
        // Without ticks nothing follows the temperatures any more. Restore and let the service
        // manager restart us.
        result = &mut ticker => {
            error!("control loop stopped unexpectedly: {result:?}");
            exit_code = ExitCode::FAILURE;
        }
        result = Arc::clone(&daemon).serve(listener) => {
            error!("socket server stopped: {result:?}");
            exit_code = ExitCode::FAILURE;
        }
    }

    ticker.abort();
    if let Some(hotkey) = &hotkey {
        hotkey.abort();
    }
    if let Some(bridge) = &bridge {
        bridge.abort();
    }
    let (restored, backend) = shut_down_backend(Arc::clone(&daemon.backend)).await;
    for note in backend.shutdown_notes() {
        warn!("{note}");
    }
    if !restored {
        exit_code = ExitCode::FAILURE;
    }
    info!("powerchordd exited");
    Ok(exit_code)
}

#[cfg(test)]
mod tests {
    use super::*;

    const RESTORE: &str = "--restore-firmware-fans";

    #[test]
    fn fan_restore_flag_is_exclusive_with_modes_that_must_not_write() {
        assert!(Args::try_parse_from(["powerchordd", RESTORE]).is_ok());
        for other in ["--mock", "--read-only", "--backend=mock"] {
            for args in [[RESTORE, other], [other, RESTORE]] {
                let args = ["powerchordd"].into_iter().chain(args);
                assert!(Args::try_parse_from(args).is_err(), "{other}");
            }
        }
    }

    #[test]
    fn the_unit_restores_fans_after_the_daemon_died() {
        let unit = include_str!("../../../packaging/systemd/powerchordd.service");
        assert!(unit.contains("\nExecStopPost=/usr/bin/powerchordd --restore-firmware-fans\n"));
        // A stuck one is ended first. Only the main process sends the signs of life.
        assert!(unit.contains("\nWatchdogSec=30\n"));
        assert!(unit.contains("\nNotifyAccess=main\n"));
    }

    #[test]
    fn the_unit_keeps_the_record_of_changed_limits_across_restarts() {
        let unit = include_str!("../../../packaging/systemd/powerchordd.service");
        assert!(unit.contains("\nRuntimeDirectory=powerchord\nRuntimeDirectoryPreserve=yes\n"));
    }
}
