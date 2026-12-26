//! A simulated desktop that speaks the four tools' formats and obeys their switch commands.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::display::{CommandOutput, CommandRunner, CommandSpec, DisplayBackendKind};

pub const ALL_BACKENDS: [DisplayBackendKind; 4] = [
    DisplayBackendKind::KdeKscreen,
    DisplayBackendKind::Hyprland,
    DisplayBackendKind::Sway,
    DisplayBackendKind::X11Xrandr,
];

/// `hyprctl systeminfo -c` with one configuration file.
pub fn hyprland_config(text: &str) -> String {
    format!(
        "Hyprland 0.52.0\nMonitor info:\n\t\tvrr capable 1\n\n======Config-Start======\n\n\n\
         Config File: /home/user/.config/hypr/hyprland.conf: Read Succeeded\n{text}\n\
         ======Config-End========\n"
    )
}

#[derive(Debug, Clone, PartialEq)]
pub struct FakeOutput {
    pub name: &'static str,
    pub connected: bool,
    pub enabled: bool,
    /// (width, height, mHz)
    pub modes: Vec<(u32, u32, u32)>,
    pub current: usize,
    pub x: i32,
    pub scale: f64,
    pub rotated: bool,
    /// Variable refresh, not reported by xrandr.
    pub vrr: bool,
}

pub fn output(name: &'static str, modes: &[(u32, u32, u32)], current: usize) -> FakeOutput {
    FakeOutput {
        name,
        connected: true,
        enabled: true,
        modes: modes.to_vec(),
        current,
        x: 0,
        scale: 1.0,
        rotated: false,
        vrr: false,
    }
}

/// What a setter asks of one output.
#[derive(Debug)]
struct Change {
    at: usize,
    enable: bool,
    mode: Option<usize>,
    x: Option<i32>,
    scale: Option<f64>,
    rotated: Option<bool>,
}

impl Change {
    fn new(at: usize) -> Self {
        Self {
            at,
            enable: false,
            mode: None,
            x: None,
            scale: None,
            rotated: None,
        }
    }
}

/// How the desktop reacts to a switch command.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reaction {
    Obey,
    /// Exit code 0, but nothing happens.
    Ignore,
    /// The tool reports an error the way it really does.
    Reject,
    /// Takes effect only after this many further queries.
    Delay(u32),
    /// Applies the mode and moves the other outputs. They stay there until told to move back.
    DisplaceOther,
    /// The same, but the other outputs can no longer be moved.
    PinOther,
    /// Applies the mode and turns on outputs that were off.
    WakeOther,
    /// Turns the output off. It can be turned on again.
    Disable,
    /// Turns the output off for good.
    Kill,
    /// Applies the mode at the first listed (lower) resolution instead.
    ChangeResolution,
    /// Picks another mode of the same size and rate, if there is one.
    WrongDuplicate,
    /// Applies the mode but turns variable refresh on.
    EnableVrr,
    /// A cable is pulled while the mode is being set.
    Unplug,
}

#[derive(Debug)]
pub struct State {
    pub outputs: Vec<FakeOutput>,
    pub reaction: Reaction,
    pub commands: Vec<String>,
    pub switches: u32,
    pub queries: u32,
    pub broken: bool,
    /// The tool stops answering after this many setters.
    pub break_after: Option<u32>,
    pub lid_closed: bool,
    pending: Option<(u32, usize, usize)>,
}

#[derive(Clone)]
pub struct FakeDesktop {
    pub kind: DisplayBackendKind,
    pub state: Arc<Mutex<State>>,
}

impl FakeDesktop {
    pub fn new(kind: DisplayBackendKind, outputs: Vec<FakeOutput>) -> Self {
        Self {
            kind,
            state: Arc::new(Mutex::new(State {
                outputs,
                reaction: Reaction::Obey,
                commands: Vec::new(),
                switches: 0,
                queries: 0,
                broken: false,
                break_after: None,
                lid_closed: false,
                pending: None,
            })),
        }
    }

    pub fn reacting(self, reaction: Reaction) -> Self {
        self.edit(|s| s.reaction = reaction);
        self
    }

    pub fn edit<T>(&self, change: impl FnOnce(&mut State) -> T) -> T {
        change(&mut self.state.lock().unwrap())
    }

    pub fn outputs(&self) -> Vec<FakeOutput> {
        self.edit(|s| s.outputs.clone())
    }

    pub fn mhz(&self, name: &str) -> u32 {
        self.edit(|s| {
            let o = s.outputs.iter().find(|o| o.name == name).unwrap();
            o.modes[o.current].2
        })
    }

    pub fn switches(&self) -> u32 {
        self.edit(|s| s.switches)
    }

    fn mode_id(&self, index: usize, (w, h, mhz): (u32, u32, u32)) -> String {
        match self.kind {
            DisplayBackendKind::KdeKscreen => format!("{}", index + 1),
            DisplayBackendKind::Hyprland => format!("{w}x{h}@{:.2}Hz", mhz as f64 / 1000.0),
            DisplayBackendKind::Sway => format!("{w}x{h}@{:.3}Hz", mhz as f64 / 1000.0),
            _ => format!("0x{:x}", 0x40 + index),
        }
    }

    fn render(&self, outputs: &[FakeOutput]) -> String {
        match self.kind {
            DisplayBackendKind::KdeKscreen => self.render_kde(outputs),
            DisplayBackendKind::Hyprland => self.render_hyprland(outputs),
            DisplayBackendKind::Sway => self.render_sway(outputs),
            _ => self.render_xrandr(outputs),
        }
    }

    fn render_kde(&self, outputs: &[FakeOutput]) -> String {
        let outputs: Vec<_> = outputs
            .iter()
            .enumerate()
            .map(|(id, o)| {
                let modes: Vec<_> = o
                    .modes
                    .iter()
                    .enumerate()
                    .map(|(i, &(w, h, mhz))| {
                        serde_json::json!({
                            "id": self.mode_id(i, (w, h, mhz)),
                            "name": format!("{w}x{h}@{}", (mhz + 500) / 1000),
                            // KWin hands out f32 values widened to f64.
                            "refreshRate": f64::from(mhz as f32 / 1000.0),
                            "size": {"width": w, "height": h},
                        })
                    })
                    .collect();
                serde_json::json!({
                    "id": id + 1, "name": o.name, "connected": o.connected,
                    "enabled": o.enabled, "currentModeId": self.mode_id(o.current, (0, 0, 0)),
                    "preferredModes": ["1"], "modes": modes, "pos": {"x": o.x, "y": 0},
                    "scale": o.scale, "rotation": if o.rotated { 2 } else { 1 },
                    "clones": [], "replicationSource": 0, "vrrPolicy": if o.vrr { 1 } else { 0 }, "priority": id + 1,
                    "hdr": false, "wcg": false, "brightness": 0.8,
                })
            })
            .collect();
        serde_json::json!({"outputs": outputs, "screen": {"id": 0}}).to_string()
    }

    fn render_hyprland(&self, outputs: &[FakeOutput]) -> String {
        let monitors: Vec<_> = outputs
            .iter()
            .filter(|o| o.connected)
            .enumerate()
            .map(|(id, o)| {
                let (w, h, mhz) = o.modes[o.current];
                let modes: Vec<_> = o.modes.iter().map(|&m| self.mode_id(0, m)).collect();
                serde_json::json!({
                    "id": id, "name": o.name, "width": w, "height": h,
                    "refreshRate": mhz as f64 / 1000.0, "x": o.x, "y": 0,
                    "scale": (o.scale * 100.0).round() / 100.0,
                    "transform": if o.rotated { 1 } else { 0 }, "dpmsStatus": true, "vrr": o.vrr,
                    "disabled": !o.enabled, "currentFormat": "XRGB8888", "mirrorOf": "none",
                    "availableModes": modes, "colorManagementPreset": "srgb",
                    "sdrBrightness": 1.0, "sdrSaturation": 1.0, "sdrMinLuminance": 0.2,
                    "sdrMaxLuminance": 80,
                })
            })
            .collect();
        serde_json::Value::from(monitors).to_string()
    }

    fn render_sway(&self, outputs: &[FakeOutput]) -> String {
        let outputs: Vec<_> = outputs
            .iter()
            .filter(|o| o.connected)
            .map(|o| {
                let mode = |&(w, h, mhz): &(u32, u32, u32)| {
                    serde_json::json!({"width": w, "height": h, "refresh": mhz,
                        "picture_aspect_ratio": "none"})
                };
                let mut json = serde_json::json!({"name": o.name, "active": o.enabled,
                    "rect": {"x": o.x, "y": 0, "width": 0, "height": 0},
                    "modes": []});
                if o.enabled {
                    json["modes"] = o.modes.iter().map(mode).collect();
                    json["scale"] = o.scale.into();
                    json["transform"] = if o.rotated { "90" } else { "normal" }.into();
                    json["adaptive_sync_status"] =
                        if o.vrr { "enabled" } else { "disabled" }.into();
                    json["current_mode"] = mode(&o.modes[o.current]);
                }
                json
            })
            .collect();
        serde_json::Value::from(outputs).to_string()
    }

    fn render_xrandr(&self, outputs: &[FakeOutput]) -> String {
        let mut text = "Screen 0: minimum 320 x 200, current 4480 x 1440, maximum 16384 x 16384\n"
            .to_string();
        for o in outputs {
            text.push_str(o.name);
            text.push_str(if o.connected { " connected" } else { " disconnected" });
            if o.connected && o.enabled {
                let (mut w, mut h, _) = o.modes[o.current];
                if o.rotated {
                    std::mem::swap(&mut w, &mut h);
                }
                let turn = if o.rotated { "left" } else { "normal" };
                let id = self.mode_id(o.current, (0, 0, 0));
                text.push_str(&format!(" {w}x{h}+{}+0 ({id}) {turn}", o.x));
            }
            text.push_str(" (normal left inverted right x axis y axis) 344mm x 215mm\n");
            text.push_str("\tIdentifier: 0x42\n\tPanning:    0x0+0+0\n");
            text.push_str(&format!("\tTransform:  {:.6} 0.000000 0.000000\n", o.scale));
            text.push_str(&format!("\t            0.000000 {:.6} 0.000000\n", o.scale));
            text.push_str("\t            0.000000 0.000000 1.000000\n\t           filter: \n");
            if !o.connected {
                continue;
            }
            for (i, &(w, h, mhz)) in o.modes.iter().enumerate() {
                // 1000 x 1000 total pixels make the clock in MHz equal the rate in Hz.
                let clock = mhz as f64 / 1000.0;
                let current = if o.enabled && i == o.current { " *current" } else { "" };
                let preferred = if i == 0 { " +preferred" } else { "" };
                text.push_str(&format!(
                    "  {w}x{h} ({}) {clock:6.3}MHz +HSync -VSync{current}{preferred}\n",
                    self.mode_id(i, (0, 0, 0))
                ));
                text.push_str(&format!(
                    "        h: width  {w:4} start    0 end    0 total 1000 skew    0 clock  60.00KHz\n"
                ));
                text.push_str(&format!(
                    "        v: height {h:4} start    0 end    0 total 1000           clock {clock:6.2}Hz\n"
                ));
            }
        }
        text
    }

    /// Resolves a setter to per-output changes the way each tool does.
    fn parse_setter(&self, state: &State, command: &CommandSpec) -> Vec<Change> {
        let args: Vec<&str> = command.args.iter().map(String::as_str).collect();
        let mut changes: Vec<Change> = Vec::new();
        let mut settings: Vec<(usize, &str, &str)> = Vec::new();
        let mut open = |name: &str| {
            let at = state.outputs.iter().position(|o| o.name == name).unwrap();
            changes.push(Change::new(at));
            changes.len() - 1
        };
        match self.kind {
            DisplayBackendKind::KdeKscreen => {
                let mut last = ("", 0);
                for arg in &args {
                    let rest = arg.strip_prefix("output.").unwrap();
                    let (name, setting) = rest.split_once('.').unwrap();
                    if last.0 != name {
                        last = (name, open(name));
                    }
                    let (key, value) = setting.split_once('.').unwrap_or((setting, ""));
                    settings.push((last.1, key, value));
                }
            }
            DisplayBackendKind::Hyprland => {
                assert_eq!(args[..2], ["keyword", "monitor"]);
                let fields: Vec<&str> = args[2].split(',').collect();
                let at = open(fields[0]);
                let turn = fields.iter().position(|f| *f == "transform");
                settings.extend([
                    (at, "enable", ""),
                    (at, "mode", fields[1]),
                    (at, "position", fields[2]),
                    (at, "scale", fields[3]),
                    (at, "rotation", turn.map_or("0", |i| fields[i + 1])),
                ]);
            }
            DisplayBackendKind::Sway => {
                assert_eq!(args[0], "-r");
                let negative = args.iter().any(|a| a.starts_with('-') && a.len() > 2);
                assert!(!negative || args[1] == "--", "swaymsg would take it for an option");
                let words: Vec<&str> = args[1..].iter().filter(|a| **a != "--").copied().collect();
                for part in words.split(|word| *word == ";") {
                    assert_eq!(part[0], "output");
                    let at = open(part[1]);
                    let mut words = part[2..].iter().copied();
                    while let Some(key) = words.next() {
                        match key {
                            "enable" => settings.push((at, key, "")),
                            "position" => {
                                settings.push((at, key, words.next().unwrap()));
                                assert_eq!(words.next(), Some("0"));
                            }
                            "transform" => settings.push((at, "rotation", words.next().unwrap())),
                            _ => settings.push((at, key, words.next().unwrap())),
                        }
                    }
                }
            }
            _ => {
                let mut at = 0;
                let mut words = args.iter().copied();
                while let Some(key) = words.next() {
                    match key {
                        "--output" => at = open(words.next().unwrap()),
                        "--primary" => {}
                        "--mode" => {
                            settings.push((at, "enable", ""));
                            settings.push((at, "mode", words.next().unwrap()));
                        }
                        "--pos" => settings.push((at, "position", words.next().unwrap())),
                        "--rotate" => settings.push((at, "rotation", words.next().unwrap())),
                        "--reflect" => assert_eq!(words.next(), Some("normal")),
                        "--transform" => settings.push((at, "matrix", words.next().unwrap())),
                        _ => panic!("unexpected xrandr option {key}"),
                    }
                }
            }
        }
        for (index, key, value) in settings {
            let change = &mut changes[index];
            let modes = &state.outputs[change.at].modes;
            match key {
                "enable" => change.enable = true,
                "mode" => {
                    let mode = (0..modes.len()).find(|&i| self.mode_id(i, modes[i]) == value);
                    assert!(mode.is_some(), "mode {value} is not advertised");
                    change.mode = mode;
                }
                "position" => {
                    change.x = Some(value.split([',', 'x']).next().unwrap().parse().unwrap());
                }
                "scale" => change.scale = Some(value.parse().unwrap()),
                "matrix" => {
                    // xrandr truncates to 16.16 fixed point.
                    let first: f64 = value.split(',').next().unwrap().parse().unwrap_or(1.0);
                    change.scale = Some((first * 65536.0).trunc() / 65536.0);
                }
                "rotation" => {
                    change.rotated = Some(match value {
                        "normal" | "0" => false,
                        "left" | "1" | "90" => true,
                        _ => panic!("unexpected rotation {value}"),
                    });
                }
                _ => panic!("unexpected setting {key}"),
            }
        }
        changes
    }

    fn carry_out(state: &mut State, change: &Change) {
        let output = &mut state.outputs[change.at];
        output.enabled |= change.enable;
        output.current = change.mode.unwrap_or(output.current);
        output.x = change.x.unwrap_or(output.x);
        output.scale = change.scale.unwrap_or(output.scale);
        output.rotated = change.rotated.unwrap_or(output.rotated);
    }

    fn set_mode(state: &mut State, at: usize, mode: usize) {
        state.outputs[at].current = mode;
    }
}

impl CommandRunner for FakeDesktop {
    fn run(&self, command: &CommandSpec) -> Result<CommandOutput, String> {
        let mut state = self.state.lock().unwrap();
        state.commands.push(command.command_line());
        let expected = match self.kind {
            DisplayBackendKind::KdeKscreen => "kscreen-doctor",
            DisplayBackendKind::Hyprland => "hyprctl",
            DisplayBackendKind::Sway => "swaymsg",
            _ => "xrandr",
        };
        assert_eq!(command.program, expected, "probed a foreign tool");
        if state.broken || state.break_after.is_some_and(|n| state.switches >= n) {
            return Err(format!("{expected} zaman aşımına uğradı"));
        }
        let ok = |stdout: &str| {
            Ok(CommandOutput {
                success: true,
                stdout: stdout.to_string(),
                stderr: String::new(),
            })
        };
        let line = command.args.join(" ");
        if line.contains("getoption") {
            return ok(r#"{"option": "misc:vrr", "int": 0, "set": false }"#);
        }
        if line == "systeminfo -c" {
            return ok(&hyprland_config("monitor = , preferred, auto, 1"));
        }
        if ["-j", "-j monitors all", "-r -t get_outputs", "--current --verbose"]
            .contains(&line.as_str())
        {
            state.queries += 1;
            if let Some((left, at, mode)) = state.pending.take() {
                if left == 0 {
                    Self::set_mode(&mut state, at, mode);
                } else {
                    state.pending = Some((left - 1, at, mode));
                }
            }
            return ok(&self.render(&state.outputs));
        }

        let changes = self.parse_setter(&state, command);
        state.switches += 1;
        // Side effects happen once; later setters are obeyed.
        let first = state.switches == 1;
        let at = changes[0].at;
        let mode = changes[0].mode.expect("every setter names a mode");
        let reaction = state.reaction;
        let obey = |state: &mut State| {
            for change in &changes {
                let pinned = reaction == Reaction::PinOther && change.at != panel_at(state);
                let dead = reaction == Reaction::Kill && !state.outputs[change.at].enabled;
                if !pinned && !dead {
                    Self::carry_out(state, change);
                }
            }
        };
        match reaction {
            Reaction::Obey => obey(&mut state),
            Reaction::Ignore => {}
            Reaction::Reject => {
                return Ok(match self.kind {
                    DisplayBackendKind::Hyprland => CommandOutput {
                        success: true,
                        stdout: "keyword can't work with non-legacy parsers. Use eval.".into(),
                        stderr: String::new(),
                    },
                    DisplayBackendKind::Sway => CommandOutput {
                        success: false,
                        stdout: r#"[{"success": false, "error": "rejected"}]"#.into(),
                        stderr: String::new(),
                    },
                    _ => CommandOutput {
                        success: false,
                        stdout: String::new(),
                        stderr: "Configure crtc 0 failed\n".into(),
                    },
                });
            }
            Reaction::Delay(queries) => state.pending = Some((queries, at, mode)),
            Reaction::DisplaceOther
            | Reaction::PinOther
            | Reaction::WakeOther
            | Reaction::Disable
            | Reaction::Kill => {
                obey(&mut state);
                for (i, o) in state.outputs.iter_mut().enumerate().filter(|_| first) {
                    match reaction {
                        Reaction::Disable | Reaction::Kill => o.enabled &= i != at,
                        Reaction::WakeOther => o.enabled = true,
                        _ if i != at => o.x += 100,
                        _ => {}
                    }
                }
            }
            Reaction::ChangeResolution => {
                obey(&mut state);
                if first {
                    Self::set_mode(&mut state, at, 0);
                }
            }
            Reaction::WrongDuplicate => {
                obey(&mut state);
                let modes = &state.outputs[at].modes;
                let twin = (0..modes.len()).find(|&i| i != mode && modes[i] == modes[mode]);
                if let Some(twin) = twin.filter(|_| first) {
                    Self::set_mode(&mut state, at, twin);
                }
            }
            Reaction::EnableVrr => {
                obey(&mut state);
                state.outputs[at].vrr = true;
            }
            Reaction::Unplug => {
                for (i, o) in state.outputs.iter_mut().enumerate() {
                    if i != at {
                        o.connected = false;
                        o.enabled = false;
                    }
                }
            }
        }
        ok(match self.kind {
            DisplayBackendKind::Hyprland => "ok",
            DisplayBackendKind::Sway => r#"[{"success": true}]"#,
            _ => "",
        })
    }

    fn pause(&self, _: Duration) {}

    fn lid_closed(&self) -> bool {
        self.edit(|s| s.lid_closed)
    }
}

fn panel_at(state: &State) -> usize {
    state.outputs.iter().position(|o| o.name.starts_with("eDP")).unwrap()
}
