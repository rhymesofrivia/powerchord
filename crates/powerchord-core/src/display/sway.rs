//! Sway via `swaymsg`. `output <name> mode` merges into the existing output configuration,
//! so scale, position, transform and adaptive sync are left as they are.

use std::collections::BTreeMap;

use serde::Deserialize;

use super::undo::Restore;
use super::{CommandOutput, CommandSpec, DisplayMode, DisplayOutput, VariableRefresh};

#[derive(Deserialize)]
struct Output {
    name: String,
    #[serde(default)]
    active: bool,
    #[serde(default)]
    rect: Rect,
    #[serde(default)]
    scale: Option<f64>,
    #[serde(default)]
    transform: Option<String>,
    #[serde(default)]
    adaptive_sync_status: Option<String>,
    #[serde(default)]
    scale_filter: Option<String>,
    #[serde(default)]
    current_mode: Option<Mode>,
    #[serde(default)]
    modes: Vec<Mode>,
}

#[derive(Default, Deserialize)]
struct Rect {
    x: i32,
    y: i32,
}

#[derive(Deserialize)]
struct Mode {
    width: u32,
    height: u32,
    /// Already millihertz.
    refresh: u32,
}

impl Mode {
    fn into_mode(self) -> DisplayMode {
        DisplayMode {
            id: format!(
                "{}x{}@{}.{:03}Hz",
                self.width,
                self.height,
                self.refresh / 1000,
                self.refresh % 1000
            ),
            width: self.width,
            height: self.height,
            refresh_mhz: self.refresh,
            preferred: false,
            interlaced: false,
            rounding_mhz: 0,
        }
    }
}

pub(super) fn query_command() -> CommandSpec {
    CommandSpec::new("swaymsg", ["-r", "-t", "get_outputs"])
}

pub(super) fn parse(raw: &str) -> Result<Vec<DisplayOutput>, String> {
    let outputs: Vec<Output> = serde_json::from_str(raw).map_err(|err| err.to_string())?;
    Ok(outputs
        .into_iter()
        .map(|o| {
            // The same timing is often listed twice (CEA and DMT); sway cannot tell them apart.
            let mut modes: Vec<DisplayMode> = Vec::new();
            for mode in o.modes.into_iter().map(Mode::into_mode) {
                if !modes.contains(&mode) {
                    modes.push(mode);
                }
            }
            let current = o
                .current_mode
                .filter(|m| m.width > 0 && m.height > 0)
                .map(Mode::into_mode);
            let mut settings = BTreeMap::new();
            if let Some(filter) = o.scale_filter {
                settings.insert("scale_filter".to_string(), filter);
            }
            DisplayOutput {
                name: o.name,
                // Sway lists connected outputs only.
                connected: true,
                enabled: o.active,
                current_advertised: current.as_ref().is_some_and(|m| modes.contains(m)),
                current,
                modes,
                x: o.rect.x,
                y: o.rect.y,
                scale: o.scale.unwrap_or(1.0),
                transform: o.transform.unwrap_or_else(|| "normal".to_string()),
                mirrored: false,
                variable_refresh: o.adaptive_sync_status.as_deref().map(|status| {
                    if status == "enabled" {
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

pub(super) fn switch_command(output: &DisplayOutput, mode: &DisplayMode) -> CommandSpec {
    CommandSpec::new("swaymsg", ["-r", "output", &output.name, "mode", &mode.id])
}

/// Restores all outputs in one message. `--` keeps negative positions from being read as options.
pub(super) fn restore_command(restores: &[Restore]) -> CommandSpec {
    let mut args = vec!["-r".to_string(), "--".to_string()];
    for (i, restore) in restores.iter().enumerate() {
        let old = restore.before;
        if i > 0 {
            args.push(";".to_string());
        }
        args.extend(["output", &old.name].map(String::from));
        if !restore.mode_only {
            args.push("enable".to_string());
        }
        args.extend(["mode", &restore.mode.id].map(String::from));
        if !restore.mode_only {
            args.extend(["position".to_string(), old.x.to_string(), old.y.to_string()]);
            args.extend(["scale".to_string(), old.scale.to_string()]);
            args.extend(["transform", &old.transform].map(String::from));
        }
    }
    CommandSpec::new("swaymsg", args)
}

/// `swaymsg` prints one result object per command.
pub(super) fn check_reply(output: &CommandOutput) -> Result<(), String> {
    #[derive(Deserialize)]
    struct Reply {
        success: bool,
        #[serde(default)]
        error: Option<String>,
    }
    let Ok(replies) = serde_json::from_str::<Vec<Reply>>(&output.stdout) else {
        return Ok(());
    };
    match replies.into_iter().find(|r| !r.success) {
        Some(reply) => Err(reply.error.unwrap_or_else(|| "komut reddedildi".to_string())),
        None => Ok(()),
    }
}
