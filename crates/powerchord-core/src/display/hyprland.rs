//! Hyprland via `hyprctl`.
//!
//! `keyword monitor` replaces the whole monitor rule: everything not repeated falls back to its
//! default. The current state is therefore restated in full, and the switch is refused when a
//! property is active that the rule syntax cannot restate from what `hyprctl` reports.

use std::collections::BTreeMap;

use serde::Deserialize;

use super::{
    hz_to_mhz, is_safe_connector_name, CommandOutput, CommandSpec, DisplayMode, DisplayOutput,
    VariableRefresh, LISTED_RATE_ROUNDING_MHZ,
};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Monitor {
    #[serde(default)]
    id: i64,
    name: String,
    width: u32,
    height: u32,
    refresh_rate: f64,
    #[serde(default)]
    x: i32,
    #[serde(default)]
    y: i32,
    #[serde(default = "one")]
    scale: f64,
    #[serde(default)]
    transform: i64,
    #[serde(default)]
    disabled: bool,
    #[serde(default)]
    vrr: Option<bool>,
    #[serde(default)]
    current_format: Option<String>,
    #[serde(default)]
    mirror_of: Option<String>,
    #[serde(default)]
    available_modes: Vec<String>,
    #[serde(default)]
    color_management_preset: Option<String>,
    #[serde(default)]
    sdr_brightness: Option<f64>,
    #[serde(default)]
    sdr_saturation: Option<f64>,
    #[serde(default)]
    sdr_min_luminance: Option<f64>,
    #[serde(default)]
    sdr_max_luminance: Option<f64>,
}

fn one() -> f64 {
    1.0
}

pub(super) fn query_command() -> CommandSpec {
    CommandSpec::new("hyprctl", ["-j", "monitors", "all"])
}

/// `1920x1200@60.03Hz`; the original string stays the mode id.
fn parse_mode(raw: &str) -> Option<DisplayMode> {
    let (size, rate) = raw.trim().split_once('@')?;
    let (width, height) = size.split_once('x')?;
    let rate = rate.trim_end_matches("Hz").parse().ok()?;
    Some(DisplayMode {
        id: raw.trim().to_string(),
        width: width.parse().ok()?,
        height: height.parse().ok()?,
        refresh_mhz: hz_to_mhz(rate)?,
        preferred: false,
        interlaced: false,
        rounding_mhz: LISTED_RATE_ROUNDING_MHZ,
    })
}

pub(super) fn parse(raw: &str) -> Result<Vec<DisplayOutput>, String> {
    let monitors: Vec<Monitor> = serde_json::from_str(raw).map_err(|err| err.to_string())?;
    let mirror_sources: Vec<String> = monitors
        .iter()
        .filter_map(|m| m.mirror_of.clone())
        .filter(|source| source != "none")
        .collect();
    Ok(monitors
        .into_iter()
        .map(|m| {
            let mut modes: Vec<DisplayMode> = Vec::new();
            for mode in m.available_modes.iter().filter_map(|raw| parse_mode(raw)) {
                if !modes.contains(&mode) {
                    modes.push(mode);
                }
            }
            let observed = hz_to_mhz(m.refresh_rate)
                .filter(|_| m.width > 0 && m.height > 0)
                .map(|refresh_mhz| DisplayMode {
                    id: format!("{}x{}@{:.2}Hz", m.width, m.height, m.refresh_rate),
                    width: m.width,
                    height: m.height,
                    refresh_mhz,
                    preferred: false,
                    interlaced: false,
                    rounding_mhz: LISTED_RATE_ROUNDING_MHZ,
                });
            let listed_as = observed.as_ref().and_then(|current| {
                modes
                    .iter()
                    .filter(|mode| mode.same_timing(current))
                    .min_by_key(|mode| mode.refresh_mhz.abs_diff(current.refresh_mhz))
            });
            let current_advertised = listed_as.is_some();
            // Keep the exact rate, but name the mode the way hyprctl lists it.
            let current = observed.clone().map(|mut current| {
                if let Some(mode) = listed_as {
                    current.id = mode.id.clone();
                }
                current
            });

            let mut settings = BTreeMap::new();
            let mut keep = |key: &str, value: Option<String>| {
                if let Some(value) = value {
                    settings.insert(key.to_string(), value);
                }
            };
            keep("currentFormat", m.current_format);
            keep("colorManagementPreset", m.color_management_preset);
            keep("sdrBrightness", m.sdr_brightness.map(|v| v.to_string()));
            keep("sdrSaturation", m.sdr_saturation.map(|v| v.to_string()));
            keep("sdrMinLuminance", m.sdr_min_luminance.map(|v| v.to_string()));
            keep("sdrMaxLuminance", m.sdr_max_luminance.map(|v| v.to_string()));

            DisplayOutput {
                mirrored: m.mirror_of.as_deref().is_some_and(|s| s != "none")
                    || mirror_sources.contains(&m.id.to_string())
                    || mirror_sources.contains(&m.name),
                name: m.name,
                connected: true,
                enabled: !m.disabled,
                current_advertised,
                current,
                modes,
                x: m.x,
                y: m.y,
                scale: m.scale,
                transform: m.transform.to_string(),
                variable_refresh: m.vrr.map(|on| {
                    if on {
                        VariableRefresh::On
                    } else {
                        VariableRefresh::Off
                    }
                }),
                settings,
            }
        })
        .collect())
}

pub(super) fn vrr_option_command() -> CommandSpec {
    CommandSpec::new("hyprctl", ["-j", "getoption", "misc:vrr"])
}

/// Lists the text of every loaded configuration file, including sourced ones.
pub(super) fn config_command() -> CommandSpec {
    CommandSpec::new("hyprctl", ["systeminfo", "-c"])
}

/// Monitor rule properties that `hyprctl monitors` does not report, or not unambiguously.
const HIDDEN_PROPERTIES: &[&str] = &[
    "vrr",
    "addreserved",
    "reserved",
    "icc",
    "sdr_eotf",
    "supports_wide_color",
    "supports_hdr",
    "min_luminance",
    "max_luminance",
    "max_avg_luminance",
];

/// Finds a hidden property that may belong to the rule of monitor `name`. This errs on the safe
/// side: variables, `desc:` rules, wildcards and key bindings that set it all count.
fn hidden_property(config: &str, name: &str) -> Option<&'static str> {
    let mut blocks: Vec<&str> = Vec::new();
    for line in config.lines() {
        let line = line.trim();
        // Within a line `##` is an escaped hash, not a comment.
        let line = match line.split_once('#') {
            Some(("", _)) => continue,
            Some((code, _)) if !line.contains("##") => code.trim(),
            _ => line,
        };
        let (key, value) = line.split_once('=').unwrap_or((line, ""));
        let (key, value) = (key.trim(), value.trim());
        let in_misc = blocks.last() == Some(&"misc");
        let global = key == "misc:vrr" || (in_misc && key == "vrr");
        let target = value.split(',').next().unwrap_or_default().trim();
        let other_monitor = key == "monitor"
            && target != name
            && target.contains('-')
            && is_safe_connector_name(target);
        if !global && !other_monitor {
            let mut words = line.split(|c: char| !c.is_ascii_alphanumeric() && c != '_');
            if let Some(found) = words.find_map(|word| {
                HIDDEN_PROPERTIES
                    .iter()
                    .find(|property| property.eq_ignore_ascii_case(word))
            }) {
                return Some(found);
            }
        }
        if line.ends_with('{') {
            blocks.push(line.trim_end_matches('{').trim());
        } else if line.starts_with('}') {
            blocks.pop();
        }
    }
    None
}

/// The VRR policy monitor `name` runs with: the value of `misc:vrr`, once it is certain that the
/// monitor has no rule of its own.
///
/// `hyprctl monitors` only says whether VRR is on at this moment. An "off" can be the global
/// default, an override, a fullscreen-only policy that is idle, or a panel without VRR.
pub(super) fn vrr_policy(name: &str, option: &str, system_info: &str) -> Result<i64, String> {
    let unknown = || refusal("değişken yenileme (VRR) kuralı okunamadığı");
    let config = system_info
        .split_once("======Config-Start======")
        .and_then(|(_, rest)| rest.split_once("======Config-End"))
        .map(|(config, _)| config)
        .filter(|config| config.contains("Read Succeeded") && !config.contains("Read Failed"))
        .ok_or_else(unknown)?;
    if let Some(property) = hidden_property(config, name) {
        return Err(refusal(&format!("monitör kuralındaki `{property}` ayarı korunamayacağı")));
    }
    let option: serde_json::Value = serde_json::from_str(option).map_err(|_| unknown())?;
    option["int"].as_i64().ok_or_else(unknown)
}

fn refusal(why: &str) -> String {
    format!("Hyprland: {why} için mod değiştirilmedi")
}

/// `hyprctl` rounds the scale to two decimals, but Hyprland works in 1/120 steps that divide the
/// resolution evenly. Recovers that step so that a restated 1.33 does not become a new scale.
fn exact_scale(scale: f64, mode: &DisplayMode) -> Option<String> {
    let nearest = (scale * 120.0).round() as i64;
    let mut candidates = (nearest - 1..=nearest + 1).filter(|&step| {
        step > 0
            && (step as f64 / 120.0 - scale).abs() <= 0.0051
            && [mode.width, mode.height]
                .iter()
                .all(|&size| i64::from(size) * 120 % step == 0)
    });
    let step = candidates.next()?;
    if candidates.next().is_some() {
        return None;
    }
    let text = format!("{:.6}", step as f64 / 120.0);
    Some(text.trim_end_matches('0').trim_end_matches('.').to_string())
}

/// Builds the full monitor rule, or explains which property cannot be carried over.
pub(super) fn switch_command(
    output: &DisplayOutput,
    mode: &DisplayMode,
    vrr_policy: i64,
) -> Result<CommandSpec, String> {
    let refuse = |what: &str| Err(refusal(&format!("{what} korunamayacağı")));
    let setting = |key: &str| output.settings.get(key).map(String::as_str);
    let number = |key: &str| setting(key).and_then(|v| v.parse::<f64>().ok());

    if output.mirrored {
        return refuse("ekran yansıtma");
    }
    let Some(scale) = exact_scale(output.scale, mode) else {
        return refuse("kesirli ölçek");
    };
    let mut rule = format!(
        "{},{},{}x{},{scale}",
        output.name, mode.id, output.x, output.y
    );
    if output.transform != "0" {
        rule.push_str(&format!(",transform,{}", output.transform));
    }
    match setting("currentFormat") {
        Some("XRGB8888" | "XBGR8888") => {}
        Some("XRGB2101010" | "XBGR2101010") => rule.push_str(",bitdepth,10"),
        _ => return refuse("renk derinliği"),
    }
    match setting("colorManagementPreset") {
        None | Some("srgb") => {}
        // The luminance overrides behind HDR are not reported by hyprctl.
        Some(preset) if preset.starts_with("hdr") => return refuse("HDR ayarı"),
        Some(preset) if preset.bytes().all(|b| b.is_ascii_alphanumeric()) => {
            rule.push_str(&format!(",cm,{preset}"));
        }
        Some(_) => return refuse("renk yönetimi"),
    }
    if number("sdrMinLuminance").is_some_and(|v| (v - 0.2).abs() > 0.001)
        || number("sdrMaxLuminance").is_some_and(|v| v != 80.0)
    {
        return refuse("SDR parlaklık aralığı");
    }
    for (key, keyword) in [
        ("sdrBrightness", "sdrbrightness"),
        ("sdrSaturation", "sdrsaturation"),
    ] {
        if let Some(value) = number(key).filter(|v| *v != 1.0) {
            rule.push_str(&format!(",{keyword},{value}"));
        }
    }
    // The restated rule has no `vrr` and so follows misc:vrr. A state that contradicts misc:vrr
    // means an override set at runtime, which is not in the configuration files.
    match (output.variable_refresh, vrr_policy) {
        (Some(VariableRefresh::Off), 0) | (Some(VariableRefresh::On), 1) | (Some(_), 2 | 3) => {}
        _ => return refuse("değişken yenileme (VRR) kuralı"),
    }
    Ok(CommandSpec::new("hyprctl", ["keyword", "monitor", &rule]))
}

/// `hyprctl` exits with 0 even when the compositor rejects the request; only `ok` is success.
pub(super) fn check_reply(output: &CommandOutput) -> Result<(), String> {
    let reply = output.stdout.trim();
    if reply == "ok" {
        return Ok(());
    }
    if reply.contains("non-legacy") || reply.contains("unknown request") {
        return Err(
            "bu Hyprland sürümü/yapılandırması (Lua) `keyword monitor` komutunu desteklemiyor"
                .to_string(),
        );
    }
    Err(if reply.is_empty() {
        "hyprctl yanıt vermedi".to_string()
    } else {
        reply.to_string()
    })
}
