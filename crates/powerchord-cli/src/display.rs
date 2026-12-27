//! `powerchord display status` and `powerchord session-agent`.

use std::fmt::Write as _;
use std::io::Write as _;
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

use crate::locale::CliLocale;

/// Requested and observed rate for `powerchord status`.
pub fn refresh_summary(snapshot: &SystemSnapshot, loc: CliLocale) -> String {
    let requested_hz = snapshot.config.active_profile().display_refresh_hz;
    let mut text = match loc {
        CliLocale::Tr => format!("istenen {requested_hz} Hz"),
        CliLocale::En => format!("requested {requested_hz} Hz"),
    };
    let display = snapshot.telemetry.display.as_ref();
    match display.and_then(|display| display.report.as_ref()) {
        Some(report) => {
            match &report.observed {
                Some(mode) => match loc {
                    CliLocale::Tr => text.push_str(&format!(
                        "  |  gözlenen {} Hz ({}, {}x{})",
                        format_mhz(mode.refresh_mhz),
                        mode.connector,
                        mode.width,
                        mode.height
                    )),
                    CliLocale::En => text.push_str(&format!(
                        "  |  observed {} Hz ({}, {}x{})",
                        format_mhz(mode.refresh_mhz),
                        mode.connector,
                        mode.width,
                        mode.height
                    )),
                },
                None => text.push_str(loc.text("  |  gözlenen: yok", "  |  observed: none")),
            }
            if let Some(reason) = &report.reason {
                text.push_str(&format!("  |  {reason}"));
            }
        }
        None if snapshot.is_mock => {
            text.push_str(loc.text("  |  simülasyon", "  |  simulated"))
        }
        None => text.push_str(loc.text(
            "  |  gözlenen: bilinmiyor (oturum raporu yok)",
            "  |  observed: unknown (no session report)",
        )),
    }
    text
}

fn describe(output: &DisplayOutput, loc: CliLocale) -> Vec<String> {
    let kind = if output.is_internal() {
        loc.text("dahili", "internal")
    } else {
        loc.text("harici", "external")
    };
    let state = match (output.connected, output.enabled) {
        (false, _) => loc.text("bağlı değil", "disconnected"),
        (true, false) => loc.text("kapalı", "disabled"),
        (true, true) => loc.text("etkin", "enabled"),
    };
    let mut lines = vec![format!("  {} ({kind}, {state})", output.name)];
    if !output.connected {
        return lines;
    }
    if let Some(mode) = &output.current {
        lines.push(format!(
            "    {} : {}x{} @ {} Hz  [{} {}]{}",
            loc.text("Etkin mod  ", "Active mode"),
            mode.width,
            mode.height,
            format_mhz(mode.refresh_mhz),
            loc.text("mod", "mode"),
            mode.id,
            if output.current_advertised {
                ""
            } else {
                loc.text("  (özel mod)", "  (custom mode)")
            }
        ));
        let rates: Vec<String> = output.available_mhz().into_iter().map(format_mhz).collect();
        lines.push(format!(
            "    {} : {} Hz",
            loc.text("Sunulan hız", "Rates      "),
            rates.join(", ")
        ));
    }
    if output.enabled {
        lines.push(format!(
            "    {} : {} {},{}  {} {}  {} {}{}",
            loc.text("Yerleşim   ", "Layout     "),
            loc.text("konum", "pos"),
            output.x,
            output.y,
            loc.text("ölçek", "scale"),
            output.scale,
            loc.text("döndürme", "transform"),
            output.transform,
            if output.mirrored {
                loc.text("  (yansıtılıyor)", "  (mirrored)")
            } else {
                ""
            }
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
pub fn status(socket: &Path, loc: CliLocale) -> ExitCode {
    let session = DesktopSession::from_env();
    let DesktopSession::Supported(backend) = session else {
        eprintln!(
            "{}: {}",
            loc.text("Ekran durumu okunamadı", "Could not read display status"),
            session.unsupported_reason()
        );
        return ExitCode::FAILURE;
    };
    let runner = SystemRunner::default();
    let outputs = match query_outputs(backend, &runner) {
        Ok(outputs) => outputs,
        Err(err) => {
            eprintln!(
                "{}: {err}",
                loc.text("Ekran durumu okunamadı", "Could not read display status")
            );
            return ExitCode::FAILURE;
        }
    };
    let mut out = String::new();
    let _ = writeln!(
        out,
        "{}",
        loc.text("PowerChord — Ekran Durumu", "PowerChord — Display Status")
    );
    let _ = writeln!(out, "━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━");
    let _ = writeln!(
        out,
        "  {}: {backend}",
        loc.text("Masaüstü adaptörü", "Desktop adapter")
    );
    for line in outputs.iter().flat_map(|output| describe(output, loc)) {
        let _ = writeln!(out, "{line}");
    }
    match send_request(socket, &IpcRequest::GetSnapshot) {
        Ok(IpcResponse::Ok { snapshot }) => {
            let _ = writeln!(
                out,
                "  {}: {}",
                loc.text("Servis        ", "Daemon        "),
                refresh_summary(&snapshot, loc)
            );
            if let Some(request) = SyncRequest::from_snapshot(&snapshot) {
                let _ = writeln!(
                    out,
                    "  {} {} Hz ({}): {}",
                    loc.text("Hedef", "Target"),
                    request.target_hz,
                    loc.text("deneme", "dry-run"),
                    dry_run(backend, &runner, &outputs, &request)
                );
            }
        }
        _ => {
            let _ = writeln!(
                out,
                "  {}: {}",
                loc.text("Servis        ", "Daemon        "),
                loc.text(
                    "bağlı değil, istenen hız bilinmiyor",
                    "disconnected, requested rate unknown",
                )
            );
        }
    }
    crate::write_stdout(&out, loc)
}

pub fn session_agent(socket: PathBuf, loc: CliLocale) -> ! {
    let _ = writeln!(
        std::io::stdout(),
        "{} ({})",
        loc.text(
            "PowerChord session-agent başlatıldı",
            "PowerChord session-agent started",
        ),
        socket.display()
    );
    let mut client =
        DisplaySessionClient::for_desktop(move |request| send_request(&socket, request));
    let mut last_line = String::new();
    loop {
        if let Some(report) = client.step() {
            let observed = report.observed.as_ref().map_or_else(
                || loc.text("gözlenen mod yok", "no observed mode").to_string(),
                |mode| format!("{} {} Hz", mode.connector, format_mhz(mode.refresh_mhz)),
            );
            let line = match loc {
                CliLocale::Tr => format!(
                    "Ekran: istenen {} Hz, {observed}{}",
                    report.requested_hz,
                    report.reason.map(|r| format!(" ({r})")).unwrap_or_default()
                ),
                CliLocale::En => format!(
                    "Display: requested {} Hz, {observed}{}",
                    report.requested_hz,
                    report.reason.map(|r| format!(" ({r})")).unwrap_or_default()
                ),
            };
            if line != last_line {
                let _ = writeln!(std::io::stdout(), "{line}");
                last_line = line;
            }
        }
        thread::sleep(POLL_INTERVAL);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use powerchord_core::{HardwareBackend, MockNitro16Backend};

    #[test]
    fn refresh_summary_respects_locale() {
        let mut snap = MockNitro16Backend::in_memory().snapshot();
        snap.telemetry.display = None;
        snap.is_mock = true;
        assert!(refresh_summary(&snap, CliLocale::Tr).contains("istenen"));
        assert!(refresh_summary(&snap, CliLocale::Tr).contains("simülasyon"));
        assert!(refresh_summary(&snap, CliLocale::En).contains("requested"));
        assert!(refresh_summary(&snap, CliLocale::En).contains("simulated"));

        snap.is_mock = false;
        assert!(refresh_summary(&snap, CliLocale::Tr).contains("oturum raporu yok"));
        assert!(refresh_summary(&snap, CliLocale::En).contains("no session report"));
    }
}
