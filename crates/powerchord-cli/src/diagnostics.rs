//! `powerchord diagnostics`: renders the read-only sensor report.

use std::fmt::Write;
use std::path::Path;
use std::process::ExitCode;

use powerchord_core::{
    DiagnosticsReport, SampleStatus, SensorClass, SensorQuantity, SensorReading, SensorSample,
    TelemetrySnapshot,
};

pub fn run(json: bool) -> ExitCode {
    let report = DiagnosticsReport::collect(Path::new("/sys"));
    if !json {
        print!("{}", render(&report));
        return ExitCode::SUCCESS;
    }
    match serde_json::to_string_pretty(&report) {
        Ok(text) => {
            println!("{text}");
            ExitCode::SUCCESS
        }
        Err(err) => {
            eprintln!("JSON serileştirme hatası: {err}");
            ExitCode::FAILURE
        }
    }
}

/// CPU temperature for `powerchord status`, naming the reason when it is unknown.
pub fn cpu_temp_summary(t: &TelemetrySnapshot) -> String {
    match &t.sensors {
        Some(s) if s.cpu_temp.valid_value().is_none() => {
            format!("sıcaklık {}", status(s.cpu_temp.status))
        }
        _ => format!("{:.1} °C", t.cpu_temp_c),
    }
}

/// Fan speeds for `powerchord status`, including fans that belong to no known component.
pub fn fan_summary(t: &TelemetrySnapshot) -> String {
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
        (None, _) => format!("{name} {}", status(fan.status)),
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

fn status(status: SampleStatus) -> &'static str {
    match status {
        SampleStatus::Valid => "geçerli",
        SampleStatus::Missing => "yok",
        SampleStatus::Stale => "eski",
        SampleStatus::Invalid => "geçersiz",
        SampleStatus::Suspended => "uykuda",
    }
}

fn class(class: SensorClass) -> &'static str {
    match class {
        SensorClass::CpuPackage => "CPU paketi",
        SensorClass::CpuCore => "CPU çekirdeği",
        SensorClass::Gpu => "GPU",
        SensorClass::Storage => "Depolama",
        SensorClass::Memory => "Bellek",
        SensorClass::Board => "Anakart",
        SensorClass::CpuFan => "CPU fanı",
        SensorClass::GpuFan => "GPU fanı",
        SensorClass::Unassigned => "Atanmamış",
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

fn duty(pct: Option<u8>) -> String {
    pct.map_or("donanım yazılımı".to_string(), |pct| format!("%{pct}"))
}

fn sample_line(out: &mut String, name: &str, unit: &str, sample: &SensorSample) {
    let _ = writeln!(
        out,
        "  {name:<15}: {} [{}] {}",
        value(sample.value, unit),
        status(sample.status),
        sample.source.as_deref().unwrap_or("kaynak yok"),
    );
}

fn sensor_line(out: &mut String, r: &SensorReading) {
    let _ = writeln!(
        out,
        "  {:<13} {:>10}  {:<8} {:>6}  {}{}{}",
        class(r.class),
        value(r.value, &r.unit),
        status(r.status),
        age(r.age_ms),
        r.id,
        r.label.as_ref().map(|l| format!(" ({l})")).unwrap_or_default(),
        r.max_rpm.map(|m| format!(" [en fazla {m} RPM]")).unwrap_or_default(),
    );
}

fn render(report: &DiagnosticsReport) -> String {
    let mut out = String::from("PowerChord — Sensör Tanılama (salt-okunur)\n\n");
    sample_line(&mut out, "CPU sıcaklığı", "°C", &report.cpu_temp);
    sample_line(&mut out, "CPU fanı", "RPM", &report.cpu_fan);
    sample_line(&mut out, "GPU fanı", "RPM", &report.gpu_fan);
    match &report.fan_interface {
        Some(fan) if fan.readable => {
            let _ = writeln!(
                out,
                "  Fan denetimi   : {} (CPU {}, GPU {})",
                fan.provider,
                duty(fan.cpu_duty_pct),
                duty(fan.gpu_duty_pct)
            );
        }
        Some(fan) => {
            let _ = writeln!(out, "  Fan denetimi   : {} (okunamıyor)", fan.provider);
        }
        None => out.push_str("  Fan denetimi   : desteklenen arayüz yok\n"),
    }
    for gpu in &report.gpus {
        let _ = writeln!(
            out,
            "  Grafik aygıtı  : {} {} [{}]",
            gpu.pci_address,
            gpu.pci_vendor.as_deref().unwrap_or("?"),
            gpu.runtime_status.as_deref().unwrap_or("?")
        );
    }
    out.push_str("\nSensörler (tür, değer, durum, yaş, kaynak):\n");
    if report.sensors.is_empty() {
        out.push_str("  sensör bulunamadı\n");
    }
    for reading in &report.sensors {
        sensor_line(&mut out, reading);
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
        assert!(fan_summary(&telemetry).contains('%'));
        let sensors = telemetry.sensors.as_mut().unwrap();
        sensors.cpu_fan = SensorSample::unavailable(SampleStatus::Missing);
        sensors.gpu_fan = SensorSample::valid(0.0, "ec");
        sensors.cpu_temp = SensorSample::unavailable(SampleStatus::Invalid);
        sensors.readings.push(unassigned_fan());
        assert_eq!(fan_summary(&telemetry), "CPU yok  |  GPU 0 RPM  |  fan1 0 RPM");
        assert_eq!(cpu_temp_summary(&telemetry), "sıcaklık geçersiz");
        telemetry.sensors = None;
        let legacy = format!("CPU {} RPM", telemetry.cpu_fan_rpm);
        assert!(fan_summary(&telemetry).starts_with(&legacy));
    }

    #[test]
    fn renders_value_unit_status_age_and_source() {
        let mut report = DiagnosticsReport::collect(Path::new("/nonexistent"));
        assert!(render(&report).contains("sensör bulunamadı"));
        report.sensors.push(unassigned_fan());
        let text = render(&report);
        let line = text.lines().last().unwrap();
        for part in ["Atanmamış", "0 RPM", "geçerli", "0 ms", "ec@platform/ec/fan1", "Sys Fan", "5000"] {
            assert!(line.contains(part), "{part} missing in {line}");
        }
    }
}
