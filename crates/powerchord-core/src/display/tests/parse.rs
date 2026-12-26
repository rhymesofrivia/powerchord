//! Hand-written fixtures in the tools' real output shape, without serials or EDID data.

use super::fake::{hyprland_config, output, FakeDesktop};
use crate::display::undo::Restore;
use crate::display::*;

/// Field names and number formats as printed by kscreen-doctor 6.8; outputs are made up.
const KDE: &str = r#"{"outputs":[
 {"id":1,"name":"eDP-1","connected":true,"enabled":true,"currentModeId":"1",
  "preferredModes":["1","2"],"pos":{"x":0,"y":0},"scale":1.5,"rotation":1,"clones":[],
  "replicationSource":0,"vrrPolicy":2,"hdr":false,"wcg":false,"priority":1,"brightness":0.8,
  "modes":[
   {"id":"1","name":"2560x1600@240","refreshRate":240,"size":{"height":1600,"width":2560}},
   {"id":"2","name":"2560x1600@60","refreshRate":59.96099853515625,"size":{"height":1600,"width":2560}},
   {"id":"3","name":"2560x1600@60","refreshRate":60,"size":{"height":1600,"width":2560}},
   {"id":"5","name":"2560x1600@240","refreshRate":239.88099670410156,"size":{"height":1600,"width":2560}},
   {"id":"14","name":"1600x1200@60","refreshRate":59.86899948120117,"size":{"height":1200,"width":1600}}]},
 {"id":2,"name":"HDMI-A-1","connected":true,"enabled":true,"currentModeId":"30",
  "preferredModes":["30"],"pos":{"x":1707,"y":0},"scale":1,"rotation":2,"clones":[],
  "replicationSource":0,"vrrPolicy":0,
  "modes":[{"id":"30","name":"3840x2160@60","refreshRate":59.997,"size":{"width":3840,"height":2160}}]},
 {"id":3,"name":"eDP-2","connected":false,"enabled":false,"currentModeId":"","modes":[]}],
 "screen":{"id":0},"tabletModeAvailable":false}"#;

#[test]
fn kde_fields_and_exact_rates() {
    let outputs = kde::parse(KDE).unwrap();
    let panel = internal_panel(&outputs).unwrap();
    assert_eq!(panel.name, "eDP-1");
    assert_eq!(panel.available_mhz(), [59_961, 60_000, 239_881, 240_000]);
    assert_eq!(panel.scale, 1.5);
    assert_eq!(panel.variable_refresh, Some(VariableRefresh::Automatic));
    assert_eq!((outputs[1].x, outputs[1].transform.as_str()), (1707, "left"));

    let Decision::Switch(mode) = decide(panel, &outputs, 60, &Default::default()) else {
        panic!("expected a switch");
    };
    assert_eq!(
        kde::switch_command(panel, &mode).command_line(),
        "kscreen-doctor output.eDP-1.mode.3"
    );
}

#[test]
fn kde_mirroring_is_seen_from_both_ends() {
    let raw = KDE.replacen(r#""replicationSource":0,"vrrPolicy":0"#, r#""replicationSource":1,"vrrPolicy":0"#, 1);
    let outputs = kde::parse(&raw).unwrap();
    assert!(outputs[0].mirrored && outputs[1].mirrored);
    let decision = decide(&outputs[0], &outputs, 60, &Default::default());
    assert_eq!(decision, Decision::Keep(KeepReason::Mirrored));
}

fn hyprland(extra: &str) -> DisplayOutput {
    let base = r#""id":0,"name":"eDP-1","width":1920,"height":1200,"refreshRate":165.00200,
        "x":-1440,"y":120,"scale":1.33,"transform":0,"vrr":false,"disabled":false,
        "currentFormat":"XRGB8888","mirrorOf":"none","colorManagementPreset":"srgb",
        "sdrBrightness":1.00,"sdrSaturation":1.00,"sdrMinLuminance":0.20,"sdrMaxLuminance":80,
        "availableModes":["1920x1200@165.00Hz","1920x1200@60.03Hz","1920x1200@60.03Hz","1920x1080@60.00Hz"]"#;
    let mut fields: serde_json::Value = serde_json::from_str(&format!("{{{base}}}")).unwrap();
    let extra: serde_json::Value = serde_json::from_str(&format!("{{{extra}}}")).unwrap();
    for (key, value) in extra.as_object().unwrap() {
        fields[key] = value.clone();
    }
    hyprland::parse(&format!("[{fields}]")).unwrap().remove(0)
}

fn hyprland_rule(extra: &str, vrr: i64) -> Result<String, String> {
    let panel = hyprland(extra);
    let Decision::Switch(mode) = decide(&panel, &[], 60, &Default::default()) else {
        panic!("expected a switch");
    };
    hyprland::switch_command(&panel, &mode, vrr).map(|c| c.command_line())
}

#[test]
fn hyprland_keeps_exact_rate_original_string_and_deduplicates() {
    let panel = hyprland("");
    let current = panel.current.as_ref().unwrap();
    assert_eq!((current.refresh_mhz, current.id.as_str()), (165_002, "1920x1200@165.00Hz"));
    assert!(panel.current_advertised);
    assert_eq!(panel.available_mhz(), [60_030, 165_000]);
    assert_eq!(panel.modes.len(), 3);
}

#[test]
fn hyprland_rule_restates_every_active_property() {
    let plain = "hyprctl keyword monitor eDP-1,1920x1200@60.03Hz,-1440x120,1.333333";
    let cases = [
        ("", 0, ""),
        (r#""transform":3"#, 0, ",transform,3"),
        (r#""currentFormat":"XBGR2101010""#, 0, ",bitdepth,10"),
        (r#""colorManagementPreset":"dp3""#, 0, ",cm,dp3"),
        (r#""sdrBrightness":1.2,"sdrSaturation":0.98"#, 0, ",sdrbrightness,1.2,sdrsaturation,0.98"),
        (r#""vrr":true"#, 1, ""),
        (r#""vrr":true"#, 2, ""),
        (r#""vrr":false"#, 2, ""),
    ];
    for (extra, vrr, suffix) in cases {
        assert_eq!(hyprland_rule(extra, vrr), Ok(format!("{plain}{suffix}")), "{extra}");
    }
}

#[test]
fn hyprland_refuses_what_it_cannot_restate() {
    for (extra, vrr) in [
        // Contradicts the global policy: overridden at runtime, or no VRR support.
        (r#""vrr":true"#, 0),
        (r#""vrr":false"#, 1),
        (r#""vrr":null"#, 0),
        (r#""currentFormat":"Invalid""#, 0),
        (r#""currentFormat":null"#, 0),
        (r#""colorManagementPreset":"hdr""#, 0),
        (r#""sdrMaxLuminance":200"#, 0),
        (r#""scale":1.10"#, 0),
    ] {
        let err = hyprland_rule(extra, vrr).unwrap_err();
        assert!(err.contains("korunamayacağı"), "{extra}: {err}");
    }
    let mirrored = hyprland(r#""mirrorOf":"1""#);
    let decision = decide(&mirrored, &[], 60, &Default::default());
    assert_eq!(decision, Decision::Keep(KeepReason::Mirrored));
}

#[test]
fn hyprland_vrr_policy_must_be_certain() {
    let policy = |global: i64, config: &str| {
        let option = format!(r#"{{"option": "misc:vrr", "int": {global}, "set": true }}"#);
        hyprland::vrr_policy("eDP-1", &option, &hyprland_config(config))
    };
    for harmless in [
        "",
        "misc {\n  vrr = 2 # fullscreen\n}\nmonitor = eDP-1, 1920x1200@165, 0x0, 1.33",
        "misc:vrr = 2",
        "# monitor = eDP-1, preferred, auto, 1, vrr, 0",
        "######## VRR ########",
        "monitor = DP-1, preferred, auto, 1, vrr, 0",
        "windowrule = novrr, class:game",
    ] {
        assert_eq!(policy(2, harmless), Ok(2), "{harmless}");
    }
    for override_ in [
        "monitor = eDP-1, preferred, auto, 1, vrr, 0",
        "monitor=,preferred,auto,1,vrr,1",
        "monitor = desc:Some Panel, preferred, auto, 1, vrr, 2",
        "$panel = eDP-1, preferred, auto, 1, vrr, 0\nmonitor = $panel",
        "monitorv2 {\n  output = eDP-1\n  vrr = 0\n}",
        "misc {\n  vrr = 2\n}\nmonitorv2 {\n  output = eDP-1\n  vrr = 0\n}",
        "bind = SUPER, V, exec, hyprctl keyword monitor eDP-1,preferred,auto,1,vrr,1",
        "monitor = eDP-1, addreserved, 10, 0, 0, 0",
        "monitorv2 {\n  output = eDP-1\n  icc = /x.icc\n}",
    ] {
        for global in 0..=3 {
            assert!(policy(global, override_).is_err(), "{override_}");
        }
    }
    let option = r#"{"option": "misc:vrr", "int": 2, "set": true }"#;
    let unread = hyprland_config("").replace("Read Succeeded", "Read Failed");
    for info in ["", "unknown request", "Hyprland 0.52.0\n", &unread] {
        assert!(hyprland::vrr_policy("eDP-1", option, info).is_err(), "{info}");
    }
    assert!(hyprland::vrr_policy("eDP-1", "no such option", &hyprland_config("")).is_err());
}

#[test]
fn hyprland_scales_survive_two_decimal_rounding() {
    for (size, printed, exact) in [
        ((1920, 1200), 1.0, "1"),
        ((1920, 1200), 1.25, "1.25"),
        ((2560, 1600), 1.6, "1.6"),
        ((2560, 1600), 1.67, "1.666667"),
        ((2880, 1800), 1.5, "1.5"),
        ((3840, 2400), 2.0, "2"),
    ] {
        let mut panel = hyprland("");
        panel.scale = printed;
        let mode = DisplayMode {
            width: size.0,
            height: size.1,
            ..panel.modes[1].clone()
        };
        let rule = hyprland::switch_command(&panel, &mode, 0).unwrap();
        assert!(rule.args[2].ends_with(&format!("-1440x120,{exact}")), "{}", rule.args[2]);
    }
}

#[test]
fn hyprland_only_ok_is_success() {
    let reply = |stdout: &str| {
        hyprland::check_reply(&CommandOutput {
            success: true,
            stdout: stdout.to_string(),
            stderr: String::new(),
        })
    };
    assert!(reply("ok\n").is_ok());
    for text in ["keyword can't work with non-legacy parsers. Use eval.", "unknown request"] {
        assert!(reply(text).unwrap_err().contains("Lua"));
    }
    assert!(reply("invalid resolution ").unwrap_err().contains("invalid resolution"));
    assert!(reply("").is_err());
}

#[test]
fn sway_duplicates_custom_and_inactive_outputs() {
    let raw = r#"[
     {"name":"HDMI-A-1","active":true,"rect":{"x":1536,"y":0},"scale":1.0,"transform":"270",
      "adaptive_sync_status":"enabled","current_mode":{"width":2560,"height":1440,"refresh":143856},
      "modes":[{"width":2560,"height":1440,"refresh":143856}]},
     {"name":"eDP-1","active":true,"rect":{"x":0,"y":0},"scale":1.25,"transform":"normal",
      "adaptive_sync_status":"disabled","current_mode":{"width":1920,"height":1200,"refresh":165002},
      "modes":[{"width":1920,"height":1200,"refresh":60026,"picture_aspect_ratio":"none"},
               {"width":1920,"height":1200,"refresh":60026,"picture_aspect_ratio":"16:9"},
               {"width":1920,"height":1200,"refresh":165002}]},
     {"name":"DP-3","active":false,"current_workspace":null,"modes":[],"rect":{"x":0,"y":0}}]"#;
    let outputs = sway::parse(raw).unwrap();
    let panel = internal_panel(&outputs).unwrap();
    assert_eq!(panel.modes.len(), 2);
    assert_eq!(outputs[0].variable_refresh, Some(VariableRefresh::On));
    assert!(!outputs[2].enabled);
    let Decision::Switch(mode) = decide(panel, &outputs, 60, &Default::default()) else {
        panic!("expected a switch");
    };
    assert_eq!(
        sway::switch_command(panel, &mode).command_line(),
        "swaymsg -r output eDP-1 mode 1920x1200@60.026Hz"
    );
}

const XRANDR: &str = "\
Screen 0: minimum 320 x 200, current 3120 x 1920, maximum 16384 x 16384
eDP-1 connected primary 1200x1920+0+0 (0x4a) left (normal left inverted right x axis y axis) 344mm x 215mm
\tIdentifier: 0x42
\tTimestamp:  123
\tCRTC:       0
\tPanning:    0x0+0+0
\tTracking:   0x0+0+0
\tTransform:  1.250000 0.000000 0.000000
\t            0.000000 1.250000 0.000000
\t            0.000000 0.000000 1.000000
\t           filter: bilinear
\tnon-desktop: 0
\t\tsupported: 0, 1
  1920x1200 (0x4a) 413.000MHz +HSync -VSync *current +preferred
        h: width  1920 start 1968 end 2000 total 2000 skew    0 clock 206.50KHz
        v: height 1200 start 1203 end 1209 total 1251           clock 165.07Hz
  1920x1200 (0x4b) 150.120MHz +HSync -VSync
        h: width  1920 start 1968 end 2000 total 2000 skew    0 clock  75.06KHz
        v: height 1200 start 1203 end 1209 total 1251           clock  60.00Hz
  1920x1200 (0x4c) 150.120MHz -HSync +VSync
        h: width  1920 start 1968 end 2000 total 2000 skew    0 clock  75.06KHz
        v: height 1200 start 1203 end 1209 total 1251           clock  60.00Hz
  1920x1200 (0x4d) 150.120MHz +HSync -VSync Interlace
        h: width  1920 start 1968 end 2000 total 2000 skew    0 clock  75.06KHz
        v: height 1200 start 1203 end 1209 total 1251           clock 120.00Hz
HDMI-1 connected 1920x1080+1200+-10 (0x60) normal (normal left inverted right x axis y axis) 527mm x 296mm
\tIdentifier: 0x43
  1920x1080 (0x60) 148.352MHz +HSync +VSync *current +preferred
        h: width  1920 start 2008 end 2052 total 2200 skew    0 clock  67.43KHz
        v: height 1080 start 1084 end 1089 total 1125           clock  59.94Hz
DP-1 disconnected (normal left inverted right x axis y axis)
\tIdentifier: 0x44
";

#[test]
fn xrandr_uses_mode_xids_and_exact_clocks() {
    let outputs = xrandr::parse(XRANDR).unwrap();
    assert_eq!(outputs.len(), 3);
    let panel = internal_panel(&outputs).unwrap();
    // The rotated geometry is swapped, the mode is not.
    let current = panel.current.as_ref().unwrap();
    assert_eq!((current.width, current.height, current.refresh_mhz), (1920, 1200, 165_068));
    assert_eq!(panel.transform, "left");
    assert_eq!(panel.settings["primary"], "true");
    assert!(panel.settings["transform"].starts_with("1.250000 0.000000"));
    assert_eq!(panel.available_mhz(), [60_000, 165_068]);
    assert_eq!((outputs[1].x, outputs[1].y), (1200, -10));
    assert_eq!(outputs[1].current.as_ref().unwrap().refresh_mhz, 59_940);
    assert!(!outputs[2].connected && !outputs[2].enabled);

    // Two modelines with the same name and rate: the id picks exactly one of them.
    let Decision::Switch(mode) = decide(panel, &outputs, 60, &Default::default()) else {
        panic!("expected a switch");
    };
    assert_eq!(
        xrandr::switch_command(panel, &mode).command_line(),
        "xrandr --output eDP-1 --mode 0x4b"
    );
}

#[test]
fn malformed_output_is_an_error_and_never_a_command() {
    for kind in super::fake::ALL_BACKENDS {
        for garbage in ["", "{", "null", "error: no display"] {
            struct Garbage(&'static str);
            impl CommandRunner for Garbage {
                fn run(&self, _: &CommandSpec) -> Result<CommandOutput, String> {
                    Ok(CommandOutput {
                        success: true,
                        stdout: self.0.to_string(),
                        stderr: String::new(),
                    })
                }
                fn pause(&self, _: std::time::Duration) {}
            }
            assert!(query_outputs(kind, &Garbage(garbage)).is_err(), "{kind:?} {garbage}");
        }
    }
}

#[test]
fn rates_convert_once_and_print_without_noise() {
    assert_eq!(hz_to_mhz(59.86899948120117), Some(59_869));
    assert_eq!(hz_to_mhz(f64::NAN), None);
    assert_eq!(hz_to_mhz(0.0), None);
    assert_eq!(hz_to_mhz(1e9), None);
    assert_eq!(format_mhz(59_940), "59.94");
    assert_eq!(format_mhz(165_000), "165");
    assert_eq!(format_mhz(60_003), "60.003");
}

#[test]
fn queries_use_read_only_commands() {
    for kind in super::fake::ALL_BACKENDS {
        let desktop = FakeDesktop::new(kind, vec![output("eDP-1", &[(1920, 1200, 60_000)], 0)]);
        query_outputs(kind, &desktop).unwrap();
        assert_eq!(desktop.switches(), 0);
    }
}

#[test]
fn restore_commands_restate_the_whole_output() {
    let panel = |kind| {
        let mut panel = output("eDP-1", &[(1920, 1200, 60_000)], 0);
        (panel.x, panel.scale) = (-1280, 1.5);
        query_outputs(kind, &FakeDesktop::new(kind, vec![panel])).unwrap().remove(0)
    };
    let line = |old: &DisplayOutput, mode_only, build: fn(&[Restore]) -> CommandSpec| {
        let mode = old.current.clone().unwrap();
        build(&[Restore { before: old, mode, mode_only }]).command_line()
    };
    let kde = panel(DisplayBackendKind::KdeKscreen);
    assert_eq!(
        line(&kde, false, kde::restore_command),
        "kscreen-doctor output.eDP-1.enable output.eDP-1.mode.1 output.eDP-1.position.-1280,0 \
         output.eDP-1.scale.1.5 output.eDP-1.rotation.normal"
    );
    let sway = panel(DisplayBackendKind::Sway);
    assert_eq!(
        line(&sway, false, sway::restore_command),
        "swaymsg -r -- output eDP-1 enable mode 1920x1200@60.000Hz position -1280 0 scale 1.5 \
         transform normal"
    );
    assert_eq!(
        line(&sway, true, sway::restore_command),
        "swaymsg -r -- output eDP-1 mode 1920x1200@60.000Hz"
    );
    let mut x11 = panel(DisplayBackendKind::X11Xrandr);
    x11.transform = "left X and Y axis".to_string();
    x11.settings.insert("primary".to_string(), "true".to_string());
    // 1.333328 is 87381/65536 as printed, and one step less when it is parsed back as is.
    let matrix = "1.333328 0.000000 0.000000 / 0.000000 1.333328 0.000000 / 0.000000 0.000000 1.000000";
    x11.settings.insert("transform".to_string(), matrix.to_string());
    let text = line(&x11, false, xrandr::restore_command);
    let (start, scale) = text.split_once(" --transform ").unwrap();
    assert_eq!(
        start,
        "xrandr --output eDP-1 --mode 0x40 --pos -1280x0 --rotate left --reflect xy"
    );
    let first: f64 = scale.split(',').next().unwrap().parse().unwrap();
    assert_eq!((first * 65536.0).trunc(), 87381.0);
    assert!(scale.ends_with(" --primary"));
}
