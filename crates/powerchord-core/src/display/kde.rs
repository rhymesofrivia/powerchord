//! KDE Plasma via `kscreen-doctor`.
//!
//! `kscreen-doctor` loads the full output configuration, changes only what is named and submits
//! it atomically, so position, scale, rotation, mirroring, VRR and colour settings carry over.

use std::collections::BTreeMap;

use serde::Deserialize;
use serde_json::Value;

use super::undo::Restore;
use super::{hz_to_mhz, CommandSpec, DisplayMode, DisplayOutput, VariableRefresh};

/// Properties compared before and after a switch. Brightness is left out: it changes by itself.
const PRESERVED: &[&str] = &[
    "priority",
    "vrrPolicy",
    "overscan",
    "rgbRange",
    "hdr",
    "wcg",
    "maxBpc",
    "replicationSource",
];

#[derive(Deserialize)]
struct Root {
    outputs: Vec<Output>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Output {
    #[serde(default)]
    id: i64,
    name: String,
    #[serde(default)]
    connected: bool,
    #[serde(default)]
    enabled: bool,
    #[serde(default)]
    current_mode_id: String,
    #[serde(default)]
    preferred_modes: Vec<String>,
    #[serde(default)]
    modes: Vec<Mode>,
    #[serde(default)]
    pos: Pos,
    #[serde(default = "one")]
    scale: f64,
    #[serde(default = "no_rotation")]
    rotation: i64,
    #[serde(default)]
    clones: Vec<i64>,
    #[serde(default)]
    replication_source: i64,
    #[serde(default)]
    vrr_policy: Option<i64>,
    #[serde(flatten)]
    rest: BTreeMap<String, Value>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Mode {
    id: String,
    size: Size,
    refresh_rate: f64,
}

#[derive(Deserialize)]
struct Size {
    width: u32,
    height: u32,
}

#[derive(Default, Deserialize)]
struct Pos {
    x: i32,
    y: i32,
}

fn one() -> f64 {
    1.0
}

fn no_rotation() -> i64 {
    1
}

fn rotation_name(rotation: i64) -> String {
    match rotation {
        1 => "normal",
        2 => "left",
        4 => "inverted",
        8 => "right",
        16 => "flipped",
        32 => "flipped90",
        64 => "flipped180",
        128 => "flipped270",
        other => return other.to_string(),
    }
    .to_string()
}

pub(super) fn query_command() -> CommandSpec {
    CommandSpec::new("kscreen-doctor", ["-j"])
}

pub(super) fn parse(raw: &str) -> Result<Vec<DisplayOutput>, String> {
    let root: Root = serde_json::from_str(raw).map_err(|err| err.to_string())?;
    let mirror_sources: Vec<i64> = root
        .outputs
        .iter()
        .filter(|o| o.connected && o.enabled)
        .map(|o| o.replication_source)
        .filter(|&source| source != 0)
        .collect();
    Ok(root
        .outputs
        .into_iter()
        .map(|o| {
            let modes: Vec<DisplayMode> = o
                .modes
                .into_iter()
                .filter_map(|m| {
                    Some(DisplayMode {
                        preferred: o.preferred_modes.contains(&m.id),
                        refresh_mhz: hz_to_mhz(m.refresh_rate)?,
                        id: m.id,
                        width: m.size.width,
                        height: m.size.height,
                        interlaced: false,
                        rounding_mhz: 0,
                    })
                })
                .collect();
            let current = modes.iter().find(|m| m.id == o.current_mode_id).cloned();
            let mut settings: BTreeMap<String, String> = o
                .rest
                .iter()
                .filter(|(key, _)| PRESERVED.contains(&key.as_str()))
                .map(|(key, value)| (key.clone(), value.to_string()))
                .collect();
            if let Some(policy) = o.vrr_policy {
                settings.insert("vrrPolicy".to_string(), policy.to_string());
            }
            DisplayOutput {
                mirrored: o.replication_source != 0
                    || !o.clones.is_empty()
                    || mirror_sources.contains(&o.id),
                name: o.name,
                connected: o.connected,
                enabled: o.enabled,
                current_advertised: current.is_some(),
                current,
                modes,
                x: o.pos.x,
                y: o.pos.y,
                scale: o.scale,
                transform: rotation_name(o.rotation),
                variable_refresh: match o.vrr_policy {
                    Some(0) => Some(VariableRefresh::Off),
                    Some(1) => Some(VariableRefresh::On),
                    Some(2) => Some(VariableRefresh::Automatic),
                    _ => None,
                },
                settings,
            }
        })
        .collect())
}

pub(super) fn switch_command(output: &DisplayOutput, mode: &DisplayMode) -> CommandSpec {
    CommandSpec::new(
        "kscreen-doctor",
        [format!("output.{}.mode.{}", output.name, mode.id)],
    )
}

/// Restores all outputs in one atomic configuration.
pub(super) fn restore_command(restores: &[Restore]) -> CommandSpec {
    let mut args = Vec::new();
    for restore in restores {
        let old = restore.before;
        let mut set = |setting: String| args.push(format!("output.{}.{setting}", old.name));
        if !restore.mode_only {
            set("enable".to_string());
        }
        set(format!("mode.{}", restore.mode.id));
        if !restore.mode_only {
            set(format!("position.{},{}", old.x, old.y));
            set(format!("scale.{}", old.scale));
            set(format!("rotation.{}", old.transform));
        }
    }
    CommandSpec::new("kscreen-doctor", args)
}
