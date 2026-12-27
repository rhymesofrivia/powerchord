//! `powerchord diagnostics`: renders the read-only sensor report.

use std::fmt::Write;
use std::path::Path;
use std::process::ExitCode;

use powerchord_core::{
    DiagnosticsReport, SampleStatus, SensorClass, SensorQuantity, SensorReading, SensorSample,
    TelemetrySnapshot,
};

use crate::locale::CliLocale;

pub fn run(json: bool, loc: CliLocale) -> ExitCode {
    let report = DiagnosticsReport::collect(Path::new("/sys"));
    if !json {
        return crate::write_stdout(&render(&report, loc), loc);
    }
    match serde_json::to_string_pretty(&report) {
        Ok(mut text) => {
            text.push('\n');
            crate::write_stdout(&text, loc)
        }
        Err(err) => {
            eprintln!(
                "{}: {err}",
                loc.text("JSON serileştirme hatası", "JSON serialization error")
            );
            ExitCode::FAILURE
        }
    }
}

/// CPU temperature for `powerchord status`, naming the reason when it is unknown.
pub fn cpu_temp_summary(t: &TelemetrySnapshot, loc: CliLocale) -> String {
    match &t.sensors {
        Some(s) if s.cpu_temp.valid_value().is_none() => match loc {
            CliLocale::Tr => format!("sıcaklık {}", status(s.cpu_temp.status, loc)),
            CliLocale::En => format!("temperature {}", status(s.cpu_temp.status, loc)),
        },
        _ => format!("{:.1} °C", t.cpu_temp_c),
    }
}

/// Fan speeds for `powerchord status`, including fans that belong to no known component.
pub fn fan_summary(t: &TelemetrySnapshot, loc: CliLocale) -> String {
    let Some(sensors) = &t.sensors else {
        // Daemon without validity information.
        return format!(
            "CPU {} RPM ({}%)  |  GPU {} RPM ({}%)",
            t.cpu_fan_rpm, t.cpu_fan_pct, t.gpu_fan_rpm, t.gpu_fan_pct
        );
    };
    let known = |name: &str, fan: &SensorSample| match (fan.valid_value(), fan.percent) {
        (Some(rpm), Some(pct)) => format!("{name} {rpm:.0} RPM ({pct}%)"),
        (Some(rpm), None) => format!("{name} {rpm:.0} RPM"),
        (None, _) => format!("{name} {}", status(fan.status, loc)),
    };
    let mut parts = vec![known("CPU", &sensors.cpu_fan), known("GPU", &sensors.gpu_fan)];
    parts.extend(
        sensors
            .readings
            .iter()
            .filter(|r| r.quantity == SensorQuantity::FanSpeed)
            .filter(|r| r.class == SensorClass::Unassigned)
            .map(|r| format!("{} {}", r.channel, value(r.value, &r.unit))),
    );
    parts.join("  |  ")
}

fn status(status: SampleStatus, loc: CliLocale) -> &'static str {
    match status {
        SampleStatus::Valid => loc.text("geçerli", "valid"),
        SampleStatus::Missing => loc.text("yok", "missing"),
        SampleStatus::Stale => loc.text("eski", "stale"),
        SampleStatus::Invalid => loc.text("geçersiz", "invalid"),
        SampleStatus::Suspended => loc.text("uykuda", "asleep"),
    }
}

fn class(class: SensorClass, loc: CliLocale) -> &'static str {
    match class {
        SensorClass::CpuPackage => loc.text("CPU paketi", "CPU package"),
        SensorClass::CpuCore => loc.text("CPU çekirdeği", "CPU core"),
        SensorClass::Gpu => "GPU",
        SensorClass::Storage => loc.text("Depolama", "Storage"),
        SensorClass::Memory => loc.text("Bellek", "Memory"),
        SensorClass::Board => loc.text("Anakart", "Board"),
        SensorClass::CpuFan => loc.text("CPU fanı", "CPU fan"),
        SensorClass::GpuFan => loc.text("GPU fanı", "GPU fan"),
        SensorClass::Unassigned => loc.text("Atanmamış", "Unassigned"),
    }
}

fn value(value: Option<f32>, unit: &str) -> String {
    match value {
        Some(v) if unit == "RPM" => format!("{v:.0} {unit}"),
        Some(v) => format!("{v:.1} {unit}"),
        None => "—".to_string(),
    }
}

fn age(age_ms: Option<u64>) -> String {
    age_ms.map_or("—".to_string(), |ms| format!("{ms} ms"))
}

fn duty(pct: Option<u8>, loc: CliLocale) -> String {
    pct.map_or(
        loc.text("donanım yazılımı", "firmware").to_string(),
        |pct| match loc {
            CliLocale::Tr => format!("%{pct}"),
            CliLocale::En => format!("{pct}%"),
        },
    )
}

fn sample_line(out: &mut String, name: &str, unit: &str, sample: &SensorSample, loc: CliLocale) {
    let _ = writeln!(
        out,
        "  {name:<15}: {} [{}] {}",
        value(sample.value, unit),
        status(sample.status, loc),
        sample
            .source
            .as_deref()
            .unwrap_or_else(|| loc.text("kaynak yok", "no source")),
    );
}

fn sensor_line(out: &mut String, r: &SensorReading, loc: CliLocale) {
    let max_label = r.max_rpm.map(|m| match loc {
        CliLocale::Tr => format!(" [en fazla {m} RPM]"),
        CliLocale::En => format!(" [max {m} RPM]"),
    });
    let _ = writeln!(
        out,
        "  {:<13} {:>10}  {:<8} {:>6}  {}{}{}",
        class(r.class, loc),
        value(r.value, &r.unit),
        status(r.status, loc),
        age(r.age_ms),
        r.id,
        r.label.as_ref().map(|l| format!(" ({l})")).unwrap_or_default(),
        max_label.unwrap_or_default(),
    );
}

fn render(report: &DiagnosticsReport, loc: CliLocale) -> String {
    let mut out = String::from(loc.text(
        "PowerChord — Sensör Tanılama (salt-okunur)\n\n",
        "PowerChord — Sensor Diagnostics (read-only)\n\n",
    ));
    sample_line(
        &mut out,
        loc.text("CPU sıcaklığı", "CPU temp"),
        "°C",
        &report.cpu_temp,
        loc,
    );
    sample_line(
        &mut out,
        loc.text("CPU fanı", "CPU fan"),
        "RPM",
        &report.cpu_fan,
        loc,
    );
    sample_line(
        &mut out,
        loc.text("GPU fanı", "GPU fan"),
        "RPM",
        &report.gpu_fan,
        loc,
    );
    match &report.fan_interface {
        Some(fan) if fan.readable => {
            let _ = writeln!(
                out,
                "  {:<15}: {} (CPU {}, GPU {})",
                loc.text("Fan denetimi", "Fan control"),
                fan.provider,
                duty(fan.cpu_duty_pct, loc),
                duty(fan.gpu_duty_pct, loc)
            );
        }
        Some(fan) => {
            let _ = writeln!(
                out,
                "  {:<15}: {} ({})",
                loc.text("Fan denetimi", "Fan control"),
                fan.provider,
                loc.text("okunamıyor", "unreadable")
            );
        }
        None => {
            let _ = writeln!(
                out,
                "  {:<15}: {}",
                loc.text("Fan denetimi", "Fan control"),
                loc.text("desteklenen arayüz yok", "no supported interface")
            );
        }
    }
    for gpu in &report.gpus {
        let _ = writeln!(
            out,
            "  {:<15}: {} {} [{}]",
            loc.text("Grafik aygıtı", "Graphics device"),
            gpu.pci_address,
            gpu.pci_vendor.as_deref().unwrap_or("?"),
            gpu.runtime_status.as_deref().unwrap_or("?")
        );
    }
    out.push_str(loc.text(
        "\nSensörler (tür, değer, durum, yaş, kaynak):\n",
        "\nSensors (class, value, status, age, source):\n",
    ));
    if report.sensors.is_empty() {
        out.push_str(loc.text("  sensör bulunamadı\n", "  no sensors found\n"));
    }
    for reading in &report.sensors {
        sensor_line(&mut out, reading, loc);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use powerchord_core::{HardwareBackend, MockNitro16Backend};

    fn unassigned_fan() -> SensorReading {
        SensorReading {
            id: "ec@platform/ec/fan1".into(),
            driver: "ec".into(),
            device: "platform/ec".into(),
            channel: "fan1".into(),
            label: Some("Sys Fan".into()),
            quantity: SensorQuantity::FanSpeed,
            class: SensorClass::Unassigned,
            unit: "RPM".into(),
            value: Some(0.0),
            status: SampleStatus::Valid,
            age_ms: Some(0),
            max_rpm: Some(5000),
        }
    }

    #[test]
    fn status_does_not_show_unknown_fans_as_stopped() {
        let mut telemetry = MockNitro16Backend::new(None).snapshot().telemetry;
        assert!(fan_summary(&telemetry, CliLocale::Tr).contains('%'));
        let sensors = telemetry.sensors.as_mut().unwrap();
        sensors.cpu_fan = SensorSample::unavailable(SampleStatus::Missing);
        sensors.gpu_fan = SensorSample::valid(0.0, "ec");
        sensors.cpu_temp = SensorSample::unavailable(SampleStatus::Invalid);
        sensors.readings.push(unassigned_fan());
        assert_eq!(fan_summary(&telemetry, CliLocale::Tr), "CPU yok  |  GPU 0 RPM  |  fan1 0 RPM");
        assert_eq!(fan_summary(&telemetry, CliLocale::En), "CPU missing  |  GPU 0 RPM  |  fan1 0 RPM");
        assert_eq!(cpu_temp_summary(&telemetry, CliLocale::Tr), "sıcaklık geçersiz");
        assert_eq!(cpu_temp_summary(&telemetry, CliLocale::En), "temperature invalid");
        telemetry.sensors = None;
        let legacy = format!("CPU {} RPM", telemetry.cpu_fan_rpm);
        assert!(fan_summary(&telemetry, CliLocale::Tr).starts_with(&legacy));
    }

    #[test]
    fn renders_value_unit_status_age_and_source() {
        let mut report = DiagnosticsReport::collect(Path::new("/nonexistent"));
        assert!(render(&report, CliLocale::Tr).contains("sensör bulunamadı"));
        assert!(render(&report, CliLocale::En).contains("no sensors found"));
        report.sensors.push(unassigned_fan());
        let text_tr = render(&report, CliLocale::Tr);
        let line_tr = text_tr.lines().last().unwrap();
        for part in ["Atanmamış", "0 RPM", "geçerli", "0 ms", "ec@platform/ec/fan1", "Sys Fan", "5000"] {
            assert!(line_tr.contains(part), "{part} missing in {line_tr}");
        }
        let text_en = render(&report, CliLocale::En);
        assert!(text_en.contains("Sensor Diagnostics (read-only)"));
        let line_en = text_en.lines().last().unwrap();
        for part in ["Unassigned", "0 RPM", "valid", "0 ms", "ec@platform/ec/fan1", "Sys Fan", "[max 5000 RPM]"] {
            assert!(line_en.contains(part), "{part} missing in {line_en}");
        }
    }
}
