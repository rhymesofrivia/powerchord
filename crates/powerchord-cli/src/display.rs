//! `powerchord display status` and `powerchord session-agent`.

use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::thread;

use powerchord_core::display::{
    decide, format_mhz, internal_panel, plan_switch, query_outputs, CommandRunner, Decision,
    DisplayOutput, SystemRunner,
};
use powerchord_core::{DesktopSession, DisplayBackendKind, SyncRequest, SystemSnapshot};
use powerchord_ipc::session::{DisplaySessionClient, POLL_INTERVAL};
use powerchord_ipc::{send_request, IpcRequest, IpcResponse};

/// Requested and observed rate for `powerchord status`.
pub fn refresh_summary(snapshot: &SystemSnapshot) -> String {
    let requested_hz = snapshot.config.active_profile().display_refresh_hz;
    let mut text = format!("istenen {requested_hz} Hz");
    let display = snapshot.telemetry.display.as_ref();
    match display.and_then(|display| display.report.as_ref()) {
        Some(report) => {
            match &report.observed {
                Some(mode) => text.push_str(&format!(
                    "  |  gözlenen {} Hz ({}, {}x{})",
                    format_mhz(mode.refresh_mhz),
                    mode.connector,
                    mode.width,
                    mode.height
                )),
                None => text.push_str("  |  gözlenen: yok"),
            }
            if let Some(reason) = &report.reason {
                text.push_str(&format!("  |  {reason}"));
            }
        }
        None if snapshot.is_mock => text.push_str("  |  simülasyon"),
        None => text.push_str("  |  gözlenen: bilinmiyor (oturum raporu yok)"),
    }
    text
}

fn describe(output: &DisplayOutput) -> Vec<String> {
    let kind = if output.is_internal() { "dahili" } else { "harici" };
    let state = match (output.connected, output.enabled) {
        (false, _) => "bağlı değil",
        (true, false) => "kapalı",
        (true, true) => "etkin",
    };
    let mut lines = vec![format!("  {} ({kind}, {state})", output.name)];
    if !output.connected {
        return lines;
    }
    if let Some(mode) = &output.current {
        lines.push(format!(
            "    Etkin mod   : {}x{} @ {} Hz  [mod {}]{}",
            mode.width,
            mode.height,
            format_mhz(mode.refresh_mhz),
            mode.id,
            if output.current_advertised { "" } else { "  (özel mod)" }
        ));
        let rates: Vec<String> = output.available_mhz().into_iter().map(format_mhz).collect();
        lines.push(format!("    Sunulan hız : {} Hz", rates.join(", ")));
    }
    if output.enabled {
        lines.push(format!(
            "    Yerleşim    : konum {},{}  ölçek {}  döndürme {}{}",
            output.x,
            output.y,
            output.scale,
            output.transform,
            if output.mirrored { "  (yansıtılıyor)" } else { "" }
        ));
    }
    if let Some(vrr) = output.variable_refresh {
        lines.push(format!("    VRR         : {vrr}"));
    }
    lines
}

/// Explains what the session writer would do, without doing it.
fn dry_run(
    backend: DisplayBackendKind,
    runner: &dyn CommandRunner,
    outputs: &[DisplayOutput],
    request: &SyncRequest,
) -> String {
    let panel = match internal_panel(outputs) {
        Ok(panel) => panel,
        Err(reason) => return reason.to_string(),
    };
    match decide(panel, outputs, request.target_hz, &request.config) {
        Decision::Keep(reason) => reason.to_string(),
        Decision::Switch(mode) => match plan_switch(backend, runner, panel, &mode) {
            Ok(command) => format!(
                "{} Hz -> {}",
                format_mhz(mode.refresh_mhz),
                command.command_line()
            ),
            Err(reason) => reason,
        },
    }
}

/// Read-only: only query commands are run.
pub fn status(socket: &Path) -> ExitCode {
    let session = DesktopSession::from_env();
    let DesktopSession::Supported(backend) = session else {
        eprintln!("Ekran durumu okunamadı: {}", session.unsupported_reason());
        return ExitCode::FAILURE;
    };
    let runner = SystemRunner::default();
    let outputs = match query_outputs(backend, &runner) {
        Ok(outputs) => outputs,
        Err(err) => {
            eprintln!("Ekran durumu okunamadı: {err}");
            return ExitCode::FAILURE;
        }
    };
    println!("PowerChord — Ekran Durumu");
    println!("━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━");
    println!("  Masaüstü adaptörü: {backend}");
    for line in outputs.iter().flat_map(describe) {
        println!("{line}");
    }
    match send_request(socket, &IpcRequest::GetSnapshot) {
        Ok(IpcResponse::Ok { snapshot }) => {
            println!("  Servis        : {}", refresh_summary(&snapshot));
            if let Some(request) = SyncRequest::from_snapshot(&snapshot) {
                println!(
                    "  Hedef {} Hz (deneme): {}",
                    request.target_hz,
                    dry_run(backend, &runner, &outputs, &request)
                );
            }
        }
        _ => println!("  Servis        : bağlı değil, istenen hız bilinmiyor"),
    }
    ExitCode::SUCCESS
}

pub fn session_agent(socket: PathBuf) -> ! {
    println!("PowerChord session-agent başlatıldı ({})", socket.display());
    let mut client =
        DisplaySessionClient::for_desktop(move |request| send_request(&socket, request));
    let mut last_line = String::new();
    loop {
        if let Some(report) = client.step() {
            let observed = report.observed.as_ref().map_or_else(
                || "gözlenen mod yok".to_string(),
                |mode| format!("{} {} Hz", mode.connector, format_mhz(mode.refresh_mhz)),
            );
            let line = format!(
                "Ekran: istenen {} Hz, {observed}{}",
                report.requested_hz,
                report.reason.map(|r| format!(" ({r})")).unwrap_or_default()
            );
            if line != last_line {
                println!("{line}");
                last_line = line;
            }
        }
        thread::sleep(POLL_INTERVAL);
    }
}
