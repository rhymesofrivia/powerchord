mod diagnostics;
mod display;

use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Parser, Subcommand, ValueEnum};
use powerchord_core::{
    control_id, is_rgb_hex, normalize_hex6, ChargeLimitKind, ChordId, ControlStatus, ControlValue,
    DgpuPowerState, FanMode, KeyboardConfig, MockWorkload,
    RgbEffect, SystemSnapshot,
};
use powerchord_ipc::{default_socket_path, send_request, IpcRequest, IpcResponse};

#[derive(Debug, Parser)]
#[command(name = "powerchord", about = "PowerChord CLI client")]
struct Cli {
    /// Override daemon Unix Domain Socket path.
    #[arg(long, global = true)]
    socket: Option<PathBuf>,

    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Show current system telemetry, mode, and dGPU guard status.
    Status {
        /// Output raw JSON snapshot.
        #[arg(long)]
        json: bool,
    },
    /// Read all temperature and fan sensors once, without the daemon and without writing anything.
    Diagnostics {
        /// Output the report as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Switch active chord mode.
    Mode { mode: ModeArg },
    /// Switch fan control mode.
    Fan { mode: FanArg },
    /// Set the GPU power target of the active profile.
    ///
    /// The allowed range depends on the GPU, its firmware and the power adapter, and is checked
    /// by the daemon. `powerchord status` shows it. Requests the device cannot satisfy are
    /// refused, never rounded to another value.
    Tgp {
        /// Watts, or `default` to leave the limit to the firmware.
        #[arg(value_parser = parse_gpu_watts)]
        watts: u16,
    },
    /// Remove a GPU clock lock left behind by an older PowerChord version (NVIDIA).
    ///
    /// Also removes a lock set by other tools. Does not wake a sleeping GPU.
    #[command(name = "gpu-reset-clocks")]
    GpuResetClocks,
    /// Enable or disable the battery charge limit.
    ///
    /// 80% where the hardware takes a percentage. Some machines only offer a firmware mode that
    /// stops at a level of its own; `powerchord status` shows which kind is in use.
    #[command(name = "battery-limit")]
    BatteryLimit { state: OnOff },
    /// Control 4-zone keyboard RGB lighting.
    Rgb {
        effect: RgbEffectArg,
        /// Hex RGB color for every zone (e.g. `38bdf8` or `#38bdf8`).
        #[arg(long, default_value = "38bdf8", value_parser = parse_rgb_color)]
        color: String,
        /// Backlight brightness percentage (0..100).
        #[arg(long, default_value_t = 65)]
        brightness: u8,
        /// Turn the 30-second keyboard backlight timeout on or off.
        #[arg(long, value_enum, default_value = "on")]
        timeout: OnOff,
    },
    /// Enable or disable LCD Overdrive.
    Overdrive { state: OnOff },
    /// Inspect the displays of the running desktop session (read-only).
    Display {
        #[command(subcommand)]
        action: DisplayAction,
    },
    /// Lightweight user-session agent syncing internal display Hz with `powerchordd`.
    #[command(name = "session-agent")]
    SessionAgent,
    /// Toggle mock Nitro 16 simulation scenarios.
    Sim {
        #[command(subcommand)]
        action: SimAction,
    },
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum ModeArg {
    Low,
    Medium,
    #[value(alias = "max-llm")]
    High,
    #[value(alias = "max")]
    Unleashed,
}

impl From<ModeArg> for ChordId {
    fn from(value: ModeArg) -> Self {
        match value {
            ModeArg::Low => ChordId::Low,
            ModeArg::Medium => ChordId::Medium,
            ModeArg::High => ChordId::MaxLlm,
            ModeArg::Unleashed => ChordId::Max,
        }
    }
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum FanArg {
    Auto,
    Max,
    Custom,
}

impl From<FanArg> for FanMode {
    fn from(value: FanArg) -> Self {
        match value {
            FanArg::Auto => FanMode::Auto,
            FanArg::Max => FanMode::Max,
            FanArg::Custom => FanMode::Custom,
        }
    }
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum RgbEffectArg {
    Static,
    Breathing,
    Wave,
    Off,
}

impl From<RgbEffectArg> for RgbEffect {
    fn from(value: RgbEffectArg) -> Self {
        match value {
            RgbEffectArg::Static => RgbEffect::Static,
            RgbEffectArg::Breathing => RgbEffect::Breathing,
            RgbEffectArg::Wave => RgbEffect::Wave,
            RgbEffectArg::Off => RgbEffect::Off,
        }
    }
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum OnOff {
    On,
    Off,
}

impl OnOff {
    fn as_bool(self) -> bool {
        matches!(self, OnOff::On)
    }
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum WorkloadArg {
    Idle,
    Moderate,
    Gaming,
    Llm,
}

impl From<WorkloadArg> for MockWorkload {
    fn from(value: WorkloadArg) -> Self {
        match value {
            WorkloadArg::Idle => MockWorkload::Idle,
            WorkloadArg::Moderate => MockWorkload::Moderate,
            WorkloadArg::Gaming => MockWorkload::Gaming,
            WorkloadArg::Llm => MockWorkload::LocalLlm,
        }
    }
}

#[derive(Debug, Subcommand)]
enum DisplayAction {
    /// List outputs with their advertised rates and what the active profile would change.
    Status,
}

#[derive(Debug, Subcommand)]
enum SimAction {
    /// Simulate HDMI-A-2 cable connected/disconnected.
    Hdmi { state: OnOff },
    /// Simulate discord-phoenix keeping the dGPU awake.
    Discord { state: OnOff },
    /// Simulate AC adapter plugged/unplugged.
    Ac { state: OnOff },
    /// Simulate active system workload.
    Workload { workload: WorkloadArg },
}

fn parse_gpu_watts(raw: &str) -> Result<u16, String> {
    match raw {
        "default" => Ok(0),
        _ => match raw.parse::<u16>() {
            Ok(watts) if watts > 0 => Ok(watts),
            _ => Err("expected a whole number of watts or `default`".to_string()),
        },
    }
}

fn parse_rgb_color(raw: &str) -> Result<String, String> {
    if is_rgb_hex(raw) {
        Ok(format!("#{}", normalize_hex6(raw)))
    } else {
        Err("expected six RGB hex digits with an optional leading #".to_string())
    }
}

/// Requested GPU power target, what became of it, and the range the device allows right now.
/// What the hardware reports for a control, with the profile's request if that is something else.
fn in_force(snap: &SystemSnapshot, id: &str, requested: &str) -> String {
    let name = |value: &str| match value {
        "on" => "açık".to_string(),
        "off" => "kapalı".to_string(),
        other => other.to_string(),
    };
    match snap.controls.control(id).and_then(|state| state.observed.as_ref()) {
        Some(ControlValue::Text(observed)) if observed == requested => name(observed),
        Some(ControlValue::Text(observed)) => {
            format!("{} (istenen {})", name(observed), name(requested))
        }
        // The simulator applies its profile as is.
        _ if snap.is_mock => name(requested),
        _ => format!("bilinmiyor (istenen {})", name(requested)),
    }
}

fn gpu_power_label(snap: &SystemSnapshot) -> String {
    let watts = |value: &Option<ControlValue>| match value {
        Some(ControlValue::Number(mw)) => format!("{} W", *mw as f64 / 1000.0),
        _ => "bilinmiyor".to_string(),
    };
    let Some(state) = snap.controls.control(control_id::GPU_POWER_LIMIT) else {
        return if snap.capabilities.has_dgpu_tgp_control {
            // Older daemon without control states.
            format!("istenen {} W", snap.config.active_profile().dgpu_tgp_limit_w)
        } else {
            "firmware denetiminde".to_string()
        };
    };
    let mut label = match state.status {
        ControlStatus::Applied => format!("{} uygulandı", watts(&state.observed)),
        ControlStatus::FirmwareDefault if state.observed.is_some() => {
            format!("firmware varsayılanı ({})", watts(&state.observed))
        }
        ControlStatus::FirmwareDefault => "firmware varsayılanı".to_string(),
        ControlStatus::Unsupported => "desteklenmiyor".to_string(),
        ControlStatus::Deferred if state.requested.is_none() => {
            format!("özgün sınır geri yüklenmeyi bekliyor (şu an {})", watts(&state.observed))
        }
        ControlStatus::Deferred => format!("{} bekliyor", watts(&state.requested)),
        _ => format!(
            "istenen {}, okunan {}",
            watts(&state.requested),
            watts(&state.observed)
        ),
    };
    if let Some(range) = &state.range {
        label.push_str(&format!(
            "  |  Aralık {} – {} W",
            range.min as f64 / 1000.0,
            range.max as f64 / 1000.0
        ));
    }
    label
}

fn charge_limit_label(snap: &SystemSnapshot) -> Option<String> {
    let limit = snap.controls.battery.charge_limit.as_ref()?;
    let kind = match (limit.kind, limit.percent) {
        (ChargeLimitKind::PercentThreshold, Some(pct)) => format!("%{pct} eşiği"),
        (ChargeLimitKind::PercentThreshold, None) if limit.observations.is_empty() => {
            "yüzde eşiği".to_string()
        }
        (ChargeLimitKind::PercentThreshold, None) => format!("yüzde eşiği: {}", limit.describe()),
        (ChargeLimitKind::LongLife, _) => "uzun ömür modu (seviyeyi firmware belirler)".into(),
        (ChargeLimitKind::Conservation, _) => "koruma modu (seviyeyi firmware belirler)".into(),
        _ => "üretici koruma modu".to_string(),
    };
    let state = match limit.enabled {
        Some(true) => "açık",
        Some(false) => "kapalı",
        None => "bilinmiyor",
    };
    Some(format!("{state} · {kind}"))
}

fn is_english_locale(raw: &str) -> bool {
    raw.trim() == "en"
}

fn use_english_profile_names() -> bool {
    let config_dir = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|path| !path.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")));
    // The native GUI mirrors its selected language here for tray-only launches.
    config_dir
        .and_then(|dir| std::fs::read_to_string(dir.join("co.syndice.powerchord/tray-locale")).ok())
        .is_some_and(|raw| is_english_locale(&raw))
}

fn print_snapshot(snap: &SystemSnapshot) {
    let t = &snap.telemetry;
    let profile = snap.config.active_profile();
    let dgpu_label = match t.dgpu_power_state {
        DgpuPowerState::D3Cold => "D3cold (0.0W Uykuda)".to_string(),
        DgpuPowerState::D0Active => format!("D0 Active ({:.1}W)", t.dgpu_power_w),
    };
    let eta = t
        .estimated_hours_remaining
        .map(|h| format!("{h:.1} sa"))
        .unwrap_or_else(|| if t.on_ac_power { "Şarjda" } else { "-" }.to_string());

    // Validity comes from the additive report; an older daemon does not send one.
    let battery = &snap.controls.battery;
    let has_report = snap.controls != Default::default();
    let battery_pct = if has_report && battery.pct.is_none() {
        "bilinmiyor".to_string()
    } else {
        format!("{:.0}%", t.battery_pct)
    };
    let supply = match (has_report, battery.external_power) {
        (true, None) => "Güç kaynağı bilinmiyor",
        _ if t.on_ac_power => "AC Şarjda",
        _ => "Pilde",
    };

    println!("PowerChord — {} {}", snap.device.vendor, snap.device.model);
    println!("━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━");
    if use_english_profile_names() {
        println!("  Mode          : {}", snap.active_chord.display_name_en());
    } else {
        println!("  Mod           : {}", snap.active_chord.display_name_tr());
    }
    println!(
        "  Backend       : {}{}{}",
        snap.backend_name,
        if snap.is_mock { " [sim]" } else { "" },
        if snap.read_only { " [sizin için salt-okunur]" } else { "" }
    );
    println!(
        "  CPU           : {}  |  Yük {:.0}%  |  EPP {}  |  Boost {}",
        diagnostics::cpu_temp_summary(t),
        t.cpu_usage_pct,
        in_force(snap, control_id::CPU_EPP, &profile.cpu_epp.to_string()),
        in_force(snap, control_id::CPU_BOOST, if profile.cpu_boost { "on" } else { "off" })
    );
    if t.dgpu_power_state == DgpuPowerState::D3Cold {
        println!(
            "  dGPU ({})  : {}",
            snap.device.dgpu_model, dgpu_label
        );
    } else {
        println!(
            "  dGPU ({})  : {:.1} °C  |  Yük {:.0}%  |  {}",
            snap.device.dgpu_model,
            t.gpu_temp_c,
            t.gpu_usage_pct,
            dgpu_label
        );
    }
    if snap.capabilities.has_dgpu {
        println!("  GPU güç hedefi: {}", gpu_power_label(snap));
    }
    println!(
        "  Fanlar        : Mod {}  |  {}",
        profile.fan_mode,
        diagnostics::fan_summary(t)
    );
    println!(
        "  Pil           : {battery_pct}  |  {supply}  |  {:.1} W  |  Kalan: {eta}",
        t.battery_power_w
    );
    if let Some(limit) = charge_limit_label(snap) {
        println!("  Şarj sınırı   : {limit}");
    }
    println!("  Ekran Yenileme: {}", display::refresh_summary(snap));
    if snap.is_mock {
        println!(
            "  Simülasyon    : HDMI={}  Discord={}  AC={}  Yük={}",
            if snap.sim.hdmi_connected { "on" } else { "off" },
            if snap.sim.discord_gpu_hog { "on" } else { "off" },
            if snap.sim.on_ac_power { "on" } else { "off" },
            snap.sim.workload
        );
    } else if !snap.capabilities.dgpu_wired_outputs.is_empty() {
        println!(
            "  dGPU Çıkışları: {} (bağlı: {})",
            snap.capabilities.dgpu_wired_outputs.join(", "),
            if snap.sim.hdmi_connected { "evet" } else { "hayır" }
        );
    }
    if !t.dgpu_processes.is_empty() {
        println!("  dGPU Süreçleri:");
        for proc_info in &t.dgpu_processes {
            println!(
                "    - {} (PID {}, {} MB VRAM)",
                proc_info.name, proc_info.pid, proc_info.vram_mb
            );
        }
    }
    if !t.warnings.is_empty() {
        println!("  Uyarılar:");
        for warning in &t.warnings {
            println!("    ! {warning}");
        }
    }
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let socket = cli.socket.unwrap_or_else(default_socket_path);

    let (request, json_mode) = match cli.command {
        Command::Display {
            action: DisplayAction::Status,
        } => return display::status(&socket),
        Command::SessionAgent => display::session_agent(socket),
        Command::Diagnostics { json } => return diagnostics::run(json),
        Command::Status { json } => (IpcRequest::GetSnapshot, json),
        Command::Mode { mode } => (
            IpcRequest::SetChord {
                chord: mode.into(),
            },
            false,
        ),
        Command::Fan { mode } => (IpcRequest::SetFanMode { mode: mode.into() }, false),
        Command::Tgp { watts } => (IpcRequest::SetDgpuTgpLimit { watts }, false),
        Command::GpuResetClocks => (IpcRequest::ResetGpuClocks, false),
        Command::BatteryLimit { state } => (
            IpcRequest::SetBatteryChargeLimit80 {
                enabled: state.as_bool(),
            },
            false,
        ),
        Command::Rgb {
            effect,
            color,
            brightness,
            timeout,
        } => {
            let keyboard = KeyboardConfig {
                zones: std::array::from_fn(|_| color.clone()),
                brightness: brightness.min(100),
                effect: effect.into(),
                timeout_30s: timeout.as_bool(),
            };
            (IpcRequest::SetKeyboard { keyboard }, false)
        }
        Command::Overdrive { state } => (
            IpcRequest::SetLcdOverdrive {
                enabled: state.as_bool(),
            },
            false,
        ),
        Command::Sim { action } => match action {
            SimAction::Hdmi { state } => (
                IpcRequest::SetSimHdmi {
                    connected: state.as_bool(),
                },
                false,
            ),
            SimAction::Discord { state } => (
                IpcRequest::SetSimDiscordHog {
                    enabled: state.as_bool(),
                },
                false,
            ),
            SimAction::Ac { state } => (
                IpcRequest::SetSimAcPower {
                    on_ac: state.as_bool(),
                },
                false,
            ),
            SimAction::Workload { workload } => (
                IpcRequest::SetSimWorkload {
                    workload: workload.into(),
                },
                false,
            ),
        },
    };

    match send_request(&socket, &request) {
        Ok(IpcResponse::Ok { snapshot }) => {
            if json_mode {
                match serde_json::to_string_pretty(&snapshot) {
                    Ok(s) => println!("{s}"),
                    Err(err) => {
                        eprintln!("JSON serileştirme hatası: {err}");
                        return ExitCode::FAILURE;
                    }
                }
            } else {
                print_snapshot(&snapshot);
            }
            ExitCode::SUCCESS
        }
        Ok(IpcResponse::Error { message }) => {
            eprintln!("Hata: {message}");
            ExitCode::FAILURE
        }
        Err(err) => {
            eprintln!(
                "powerchordd servisine bağlanılamadı ({}): {err}",
                socket.display()
            );
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::CommandFactory;
    use powerchord_core::{ControlState, HardwareBackend, MockNitro16Backend};

    #[test]
    fn mode_names_and_legacy_aliases_select_the_same_profiles() {
        for (name, expected) in [
            ("high", ChordId::MaxLlm),
            ("max-llm", ChordId::MaxLlm),
            ("unleashed", ChordId::Max),
            ("max", ChordId::Max),
        ] {
            let cli = Cli::try_parse_from(["powerchord", "mode", name]).unwrap();
            let Command::Mode { mode } = cli.command else {
                panic!("expected a mode command");
            };
            assert_eq!(ChordId::from(mode), expected);
        }
    }

    #[test]
    fn rgb_cli_rejects_malformed_hex_before_connecting() {
        for malformed in ["red", "#123", "##112233", "11223344", "11:22:33", "é12345"] {
            let result = Cli::try_parse_from(["powerchord", "rgb", "static", "--color", malformed]);
            assert!(result.is_err(), "{malformed}");
        }
        for valid in ["aB123f", "#AB123F"] {
            let args = [
                "powerchord",
                "rgb",
                "breathing",
                "--color",
                valid,
                "--timeout",
                "off",
            ];
            let cli = Cli::try_parse_from(args).unwrap();
            let Command::Rgb { color, timeout, .. } = cli.command else {
                panic!("expected an RGB command");
            };
            assert_eq!(color, "#ab123f");
            assert!(!timeout.as_bool());
        }
    }

    #[test]
    fn status_does_not_present_a_request_as_active() {
        let mut snap = MockNitro16Backend::in_memory().snapshot();
        assert_eq!(in_force(&snap, control_id::CPU_EPP, "power"), "power");
        snap.is_mock = false;
        let mut epp = ControlState::new(control_id::CPU_EPP, "cpu", "", "test");
        assert_eq!(in_force(&snap, control_id::CPU_EPP, "power"), "bilinmiyor (istenen power)");
        for (observed, expected) in [
            ("power", "power"),
            ("balance_performance", "balance_performance (istenen power)"),
        ] {
            epp.observed = Some(ControlValue::Text(observed.to_string()));
            snap.controls.controls = vec![epp.clone()];
            assert_eq!(in_force(&snap, control_id::CPU_EPP, "power"), expected);
        }
    }

    #[test]
    fn locale_preference_trims_trailing_whitespace() {
        assert!(is_english_locale("en"));
        assert!(is_english_locale("en\n"));
        assert!(!is_english_locale("tr"));
        assert!(!is_english_locale(""));
    }

    #[test]
    fn tgp_help_and_parsing_name_no_fixed_device_range() {
        let mut command = Cli::command();
        let help = command
            .find_subcommand_mut("tgp")
            .unwrap()
            .render_long_help()
            .to_string();
        for fixed in ["4060", "45", "140"] {
            assert!(!help.contains(fixed), "{help}");
        }
        assert_eq!(parse_gpu_watts("default"), Ok(0));
        // Ranges are the daemon's decision, per device.
        assert_eq!(parse_gpu_watts("450"), Ok(450));
        assert!(parse_gpu_watts("0").is_err());
        assert!(parse_gpu_watts("-5").is_err());
    }
}
