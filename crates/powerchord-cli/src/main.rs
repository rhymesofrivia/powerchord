mod diagnostics;
mod display;
mod locale;

use std::fmt::Write as _;
use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Parser, Subcommand, ValueEnum};
use locale::CliLocale;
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

/// Write stdout cleanly, treating a closed downstream pipe as success.
pub(crate) fn write_stdout(text: &str, loc: CliLocale) -> ExitCode {
    let stdout = std::io::stdout();
    let mut handle = stdout.lock();
    write_stdout_to(&mut handle, text, loc)
}

pub(crate) fn write_stdout_to<W: std::io::Write>(
    writer: &mut W,
    text: &str,
    loc: CliLocale,
) -> ExitCode {
    match writer.write_all(text.as_bytes()).and_then(|()| writer.flush()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) if err.kind() == std::io::ErrorKind::BrokenPipe => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!(
                "{}: {err}",
                loc.text("Çıktı yazma hatası", "Output write error")
            );
            ExitCode::FAILURE
        }
    }
}

/// Requested GPU power target, what became of it, and the range the device allows right now.
/// What the hardware reports for a control, with the profile's request if that is something else.
fn in_force(snap: &SystemSnapshot, id: &str, requested: &str, loc: CliLocale) -> String {
    let name = |value: &str| match value {
        "on" => loc.text("açık", "on").to_string(),
        "off" => loc.text("kapalı", "off").to_string(),
        other => other.to_string(),
    };
    match snap.controls.control(id).and_then(|state| state.observed.as_ref()) {
        Some(ControlValue::Text(observed)) if observed == requested => name(observed),
        Some(ControlValue::Text(observed)) => match loc {
            CliLocale::Tr => format!("{} (istenen {})", name(observed), name(requested)),
            CliLocale::En => format!("{} (requested {})", name(observed), name(requested)),
        },
        // The simulator applies its profile as is.
        _ if snap.is_mock => name(requested),
        _ => match loc {
            CliLocale::Tr => format!("bilinmiyor (istenen {})", name(requested)),
            CliLocale::En => format!("unknown (requested {})", name(requested)),
        },
    }
}

fn gpu_power_label(snap: &SystemSnapshot, loc: CliLocale) -> String {
    let watts = |value: &Option<ControlValue>| match value {
        Some(ControlValue::Number(mw)) => format!("{} W", *mw as f64 / 1000.0),
        _ => loc.text("bilinmiyor", "unknown").to_string(),
    };
    let Some(state) = snap.controls.control(control_id::GPU_POWER_LIMIT) else {
        return if snap.capabilities.has_dgpu_tgp_control {
            // Older daemon without control states.
            let target = snap.config.active_profile().dgpu_tgp_limit_w;
            match loc {
                CliLocale::Tr => format!("istenen {target} W"),
                CliLocale::En => format!("requested {target} W"),
            }
        } else {
            loc.text("firmware denetiminde", "firmware-managed")
                .to_string()
        };
    };
    let mut label = match state.status {
        ControlStatus::Applied => match loc {
            CliLocale::Tr => format!("{} uygulandı", watts(&state.observed)),
            CliLocale::En => format!("{} applied", watts(&state.observed)),
        },
        ControlStatus::FirmwareDefault if state.observed.is_some() => match loc {
            CliLocale::Tr => format!("firmware varsayılanı ({})", watts(&state.observed)),
            CliLocale::En => format!("firmware default ({})", watts(&state.observed)),
        },
        ControlStatus::FirmwareDefault => loc
            .text("firmware varsayılanı", "firmware default")
            .to_string(),
        ControlStatus::Unsupported => loc.text("desteklenmiyor", "unsupported").to_string(),
        ControlStatus::Deferred if state.requested.is_none() => match loc {
            CliLocale::Tr => format!(
                "özgün sınır geri yüklenmeyi bekliyor (şu an {})",
                watts(&state.observed)
            ),
            CliLocale::En => format!(
                "original limit pending restore (currently {})",
                watts(&state.observed)
            ),
        },
        ControlStatus::Deferred => match loc {
            CliLocale::Tr => format!("{} bekliyor", watts(&state.requested)),
            CliLocale::En => format!("{} pending", watts(&state.requested)),
        },
        _ => match loc {
            CliLocale::Tr => format!(
                "istenen {}, okunan {}",
                watts(&state.requested),
                watts(&state.observed)
            ),
            CliLocale::En => format!(
                "requested {}, observed {}",
                watts(&state.requested),
                watts(&state.observed)
            ),
        },
    };
    if let Some(range) = &state.range {
        let min = range.min as f64 / 1000.0;
        let max = range.max as f64 / 1000.0;
        match loc {
            CliLocale::Tr => label.push_str(&format!("  |  Aralık {min} – {max} W")),
            CliLocale::En => label.push_str(&format!("  |  Range {min} – {max} W")),
        }
    }
    label
}

fn charge_limit_label(snap: &SystemSnapshot, loc: CliLocale) -> Option<String> {
    let limit = snap.controls.battery.charge_limit.as_ref()?;
    let kind = match (limit.kind, limit.percent) {
        (ChargeLimitKind::PercentThreshold, Some(pct)) => match loc {
            CliLocale::Tr => format!("%{pct} eşiği"),
            CliLocale::En => format!("{pct}% threshold"),
        },
        (ChargeLimitKind::PercentThreshold, None) if limit.observations.is_empty() => loc
            .text("yüzde eşiği", "percentage threshold")
            .to_string(),
        (ChargeLimitKind::PercentThreshold, None) => match loc {
            CliLocale::Tr => format!("yüzde eşiği: {}", limit.describe()),
            CliLocale::En => format!("percentage threshold: {}", limit.describe()),
        },
        (ChargeLimitKind::LongLife, _) => loc
            .text(
                "uzun ömür modu (seviyeyi firmware belirler)",
                "long-life mode (firmware-defined level)",
            )
            .into(),
        (ChargeLimitKind::Conservation, _) => loc
            .text(
                "koruma modu (seviyeyi firmware belirler)",
                "conservation mode (firmware-defined level)",
            )
            .into(),
        _ => loc
            .text("üretici koruma modu", "manufacturer protection mode")
            .to_string(),
    };
    let state = match limit.enabled {
        Some(true) => loc.text("açık", "on"),
        Some(false) => loc.text("kapalı", "off"),
        None => loc.text("bilinmiyor", "unknown"),
    };
    Some(format!("{state} · {kind}"))
}

fn render_snapshot(snap: &SystemSnapshot, loc: CliLocale) -> String {
    let t = &snap.telemetry;
    let profile = snap.config.active_profile();
    let dgpu_label = match t.dgpu_power_state {
        DgpuPowerState::D3Cold => loc
            .text("D3cold (0.0W Uykuda)", "D3cold (0.0W Asleep)")
            .to_string(),
        DgpuPowerState::D0Active => format!("D0 Active ({:.1}W)", t.dgpu_power_w),
    };
    let eta = t
        .estimated_hours_remaining
        .map(|h| match loc {
            CliLocale::Tr => format!("{h:.1} sa"),
            CliLocale::En => format!("{h:.1} h"),
        })
        .unwrap_or_else(|| {
            if t.on_ac_power {
                loc.text("Şarjda", "Charging")
            } else {
                "-"
            }
            .to_string()
        });

    // Validity comes from the additive report; an older daemon does not send one.
    let battery = &snap.controls.battery;
    let has_report = snap.controls != Default::default();
    let battery_pct = if has_report && battery.pct.is_none() {
        loc.text("bilinmiyor", "unknown").to_string()
    } else {
        format!("{:.0}%", t.battery_pct)
    };
    let supply = match (has_report, battery.external_power) {
        (true, None) => loc.text("Güç kaynağı bilinmiyor", "Power source unknown"),
        _ if t.on_ac_power => loc.text("AC Şarjda", "AC Charging"),
        _ => loc.text("Pilde", "On battery"),
    };

    let mut out = String::new();
    let _ = writeln!(out, "PowerChord — {} {}", snap.device.vendor, snap.device.model);
    let _ = writeln!(out, "━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━");
    let _ = match loc {
        CliLocale::Tr => writeln!(out, "  Mod           : {}", snap.active_chord.display_name_tr()),
        CliLocale::En => writeln!(out, "  Mode          : {}", snap.active_chord.display_name_en()),
    };
    let _ = writeln!(
        out,
        "  Backend       : {}{}{}",
        snap.backend_name,
        if snap.is_mock { " [sim]" } else { "" },
        if snap.read_only {
            loc.text(" [sizin için salt-okunur]", " [read-only for you]")
        } else {
            ""
        }
    );
    let _ = writeln!(
        out,
        "  CPU           : {}  |  {} {:.0}%  |  EPP {}  |  Boost {}",
        diagnostics::cpu_temp_summary(t, loc),
        loc.text("Yük", "Load"),
        t.cpu_usage_pct,
        in_force(snap, control_id::CPU_EPP, &profile.cpu_epp.to_string(), loc),
        in_force(
            snap,
            control_id::CPU_BOOST,
            if profile.cpu_boost { "on" } else { "off" },
            loc,
        )
    );
    if t.dgpu_power_state == DgpuPowerState::D3Cold {
        let _ = writeln!(out, "  dGPU ({})  : {}", snap.device.dgpu_model, dgpu_label);
    } else {
        let _ = writeln!(
            out,
            "  dGPU ({})  : {:.1} °C  |  {} {:.0}%  |  {}",
            snap.device.dgpu_model,
            t.gpu_temp_c,
            loc.text("Yük", "Load"),
            t.gpu_usage_pct,
            dgpu_label
        );
    }
    if snap.capabilities.has_dgpu {
        let _ = writeln!(
            out,
            "  {}: {}",
            loc.text("GPU güç hedefi", "GPU Power Cap "),
            gpu_power_label(snap, loc)
        );
    }
    let _ = writeln!(
        out,
        "  {}: {} {}  |  {}",
        loc.text("Fanlar        ", "Fans          "),
        loc.text("Mod", "Mode"),
        profile.fan_mode,
        diagnostics::fan_summary(t, loc)
    );
    let _ = writeln!(
        out,
        "  {}: {battery_pct}  |  {supply}  |  {:.1} W  |  {}: {eta}",
        loc.text("Pil           ", "Battery       "),
        t.battery_power_w,
        loc.text("Kalan", "Remaining")
    );
    if let Some(limit) = charge_limit_label(snap, loc) {
        let _ = writeln!(
            out,
            "  {}: {limit}",
            loc.text("Şarj sınırı   ", "Charge Limit  ")
        );
    }
    let _ = writeln!(
        out,
        "  {}: {}",
        loc.text("Ekran Yenileme", "Display Rate  "),
        display::refresh_summary(snap, loc)
    );
    if snap.is_mock {
        let _ = writeln!(
            out,
            "  {}: HDMI={}  Discord={}  AC={}  {}={}",
            loc.text("Simülasyon    ", "Simulation    "),
            if snap.sim.hdmi_connected { "on" } else { "off" },
            if snap.sim.discord_gpu_hog { "on" } else { "off" },
            if snap.sim.on_ac_power { "on" } else { "off" },
            loc.text("Yük", "Load"),
            snap.sim.workload
        );
    } else if !snap.capabilities.dgpu_wired_outputs.is_empty() {
        let _ = writeln!(
            out,
            "  {}: {} ({}: {})",
            loc.text("dGPU Çıkışları", "dGPU Outputs  "),
            snap.capabilities.dgpu_wired_outputs.join(", "),
            loc.text("bağlı", "connected"),
            if snap.sim.hdmi_connected {
                loc.text("evet", "yes")
            } else {
                loc.text("hayır", "no")
            }
        );
    }
    if !t.dgpu_processes.is_empty() {
        let _ = writeln!(
            out,
            "  {}:",
            loc.text("dGPU Süreçleri", "dGPU Processes")
        );
        for proc_info in &t.dgpu_processes {
            let _ = writeln!(
                out,
                "    - {} (PID {}, {} MB VRAM)",
                proc_info.name, proc_info.pid, proc_info.vram_mb
            );
        }
    }
    if !t.warnings.is_empty() {
        let _ = writeln!(out, "  {}:", loc.text("Uyarılar", "Warnings"));
        for warning in &t.warnings {
            let _ = writeln!(out, "    ! {warning}");
        }
    }
    out
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let loc = locale::detect();
    let socket = cli.socket.unwrap_or_else(default_socket_path);

    let (request, json_mode) = match cli.command {
        Command::Display {
            action: DisplayAction::Status,
        } => return display::status(&socket, loc),
        Command::SessionAgent => display::session_agent(socket, loc),
        Command::Diagnostics { json } => return diagnostics::run(json, loc),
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
                    Ok(mut s) => {
                        s.push('\n');
                        write_stdout(&s, loc)
                    }
                    Err(err) => {
                        eprintln!(
                            "{}: {err}",
                            loc.text("JSON serileştirme hatası", "JSON serialization error")
                        );
                        ExitCode::FAILURE
                    }
                }
            } else {
                write_stdout(&render_snapshot(&snapshot, loc), loc)
            }
        }
        Ok(IpcResponse::Error { message }) => {
            eprintln!("{}: {message}", loc.text("Hata", "Error"));
            ExitCode::FAILURE
        }
        Err(err) => {
            eprintln!(
                "{} ({}): {err}",
                loc.text(
                    "powerchordd servisine bağlanılamadı",
                    "Could not connect to powerchordd",
                ),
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
        assert_eq!(in_force(&snap, control_id::CPU_EPP, "power", CliLocale::Tr), "power");
        snap.is_mock = false;
        let mut epp = ControlState::new(control_id::CPU_EPP, "cpu", "", "test");
        assert_eq!(
            in_force(&snap, control_id::CPU_EPP, "power", CliLocale::Tr),
            "bilinmiyor (istenen power)"
        );
        assert_eq!(
            in_force(&snap, control_id::CPU_EPP, "power", CliLocale::En),
            "unknown (requested power)"
        );
        for (observed, expected_tr, expected_en) in [
            ("power", "power", "power"),
            (
                "balance_performance",
                "balance_performance (istenen power)",
                "balance_performance (requested power)",
            ),
        ] {
            epp.observed = Some(ControlValue::Text(observed.to_string()));
            snap.controls.controls = vec![epp.clone()];
            assert_eq!(in_force(&snap, control_id::CPU_EPP, "power", CliLocale::Tr), expected_tr);
            assert_eq!(in_force(&snap, control_id::CPU_EPP, "power", CliLocale::En), expected_en);
        }
    }

    #[test]
    fn write_stdout_ignores_broken_pipe_and_reports_other_errors() {
        struct FailWriter(std::io::ErrorKind);
        impl std::io::Write for FailWriter {
            fn write(&mut self, _buf: &[u8]) -> std::io::Result<usize> {
                Err(std::io::Error::new(self.0, "simulated"))
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let mut broken = FailWriter(std::io::ErrorKind::BrokenPipe);
        assert_eq!(write_stdout_to(&mut broken, "hello\n", CliLocale::En), ExitCode::SUCCESS);

        let mut other = FailWriter(std::io::ErrorKind::PermissionDenied);
        assert_eq!(write_stdout_to(&mut other, "hello\n", CliLocale::En), ExitCode::FAILURE);
    }

    #[test]
    fn renders_snapshot_in_turkish_and_english() {
        let mut snap = MockNitro16Backend::in_memory().snapshot();
        snap.active_chord = ChordId::MaxLlm;
        snap.is_mock = false;
        snap.telemetry.dgpu_power_state = DgpuPowerState::D3Cold;
        snap.capabilities.has_dgpu = true;
        snap.capabilities.dgpu_wired_outputs = vec!["HDMI-A-2".into()];
        snap.controls.battery.charge_limit = Some(powerchord_core::ChargeLimitInfo {
            kind: ChargeLimitKind::Conservation,
            enabled: Some(true),
            percent: None,
            devices: vec!["BAT1".into()],
            observations: vec![],
        });
        snap.controls.controls = vec![ControlState::new(
            control_id::GPU_POWER_LIMIT,
            "pci:test",
            "mW",
            "nvml",
        )
        .finish(ControlStatus::Unsupported, Some("locked".into()))];

        let tr = render_snapshot(&snap, CliLocale::Tr);
        for part in [
            "Mod           : Yüksek",
            "Yük ",
            "D3cold (0.0W Uykuda)",
            "GPU güç hedefi: desteklenmiyor",
            "Fanlar",
            "Pil",
            "Şarj sınırı",
            "Ekran Yenileme",
            "dGPU Çıkışları",
        ] {
            assert!(tr.contains(part), "missing `{part}` in:\n{tr}");
        }

        let en = render_snapshot(&snap, CliLocale::En);
        for part in [
            "Mode          : High",
            "Load ",
            "D3cold (0.0W Asleep)",
            "GPU Power Cap : unsupported",
            "Fans",
            "Battery",
            "Charge Limit",
            "Display Rate",
            "dGPU Outputs",
            "conservation mode (firmware-defined level)",
        ] {
            assert!(en.contains(part), "missing `{part}` in:\n{en}");
        }

        snap.controls.controls = vec![{
            let mut s = ControlState::new(control_id::GPU_POWER_LIMIT, "pci:test", "mW", "nvml");
            s.requested = Some(ControlValue::Number(60_000));
            s.finish(ControlStatus::Deferred, None)
        }];
        assert!(gpu_power_label(&snap, CliLocale::En).contains("60 W pending"));
        assert!(gpu_power_label(&snap, CliLocale::Tr).contains("60 W bekliyor"));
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
