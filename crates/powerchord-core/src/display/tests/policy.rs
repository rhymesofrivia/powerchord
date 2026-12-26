use super::fake::*;
use crate::display::*;

/// Decision for the internal panel after a round trip through the backend's own format.
fn decide_on(
    kind: DisplayBackendKind,
    outputs: Vec<FakeOutput>,
    target_hz: u16,
    config: &DisplayConfig,
) -> Decision {
    let outputs = query_outputs(kind, &FakeDesktop::new(kind, outputs)).unwrap();
    match internal_panel(&outputs) {
        Ok(panel) => decide(panel, &outputs, target_hz, config),
        Err(reason) => Decision::Keep(reason),
    }
}

fn switched_mhz(decision: Decision) -> u32 {
    match decision {
        Decision::Switch(mode) => mode.refresh_mhz,
        Decision::Keep(reason) => panic!("kept: {reason}"),
    }
}

const FHD: (u32, u32) = (1920, 1200);

fn panel(rates: &[u32], current: usize) -> Vec<FakeOutput> {
    let modes: Vec<_> = rates.iter().map(|&mhz| (FHD.0, FHD.1, mhz)).collect();
    vec![output("eDP-1", &modes, current)]
}

#[test]
fn nominal_tolerance_accepts_real_rates_and_nothing_else() {
    for (mhz, hz) in [
        (59_940, 60),
        (59_869, 60),
        (60_030, 60),
        (119_880, 120),
        (143_856, 144),
        (143_981, 144),
        (164_900, 165),
        (165_002, 165),
        (239_760, 240),
    ] {
        assert!(matches_nominal(mhz, hz), "{mhz} should be {hz} Hz");
    }
    for (mhz, hz) in [
        (144_000, 165),
        (120_000, 144),
        (75_000, 60),
        (59_500, 60),
        (50_000, 48),
        (60_000, 59),
        (60_000, 0),
    ] {
        assert!(!matches_nominal(mhz, hz), "{mhz} should not be {hz} Hz");
    }
}

#[test]
fn every_backend_picks_nominal_matches() {
    // (advertised, current index, requested, expected)
    let cases: &[(&[u32], usize, u16, u32)] = &[
        (&[165_002, 59_940], 0, 60, 59_940),
        (&[165_002, 60_000], 0, 60, 60_000),
        (&[60_000, 119_880], 0, 120, 119_880),
        (&[60_000, 120_000], 0, 120, 120_000),
        (&[60_000, 143_860], 0, 144, 143_860),
        (&[60_030, 144_000, 165_000], 0, 165, 165_000),
        (&[60_030, 164_960], 0, 165, 164_960),
        (&[60_000, 240_000, 239_881], 0, 240, 240_000),
        // Exact beats fractional when both exist and neither is running.
        (&[240_000, 59_961, 60_000, 120_000], 0, 60, 60_000),
    ];
    for kind in ALL_BACKENDS {
        for &(rates, current, target, expected) in cases {
            let decision = decide_on(kind, panel(rates, current), target, &Default::default());
            assert_eq!(switched_mhz(decision), expected, "{kind:?} {rates:?}");
        }
    }
}

#[test]
fn every_backend_refuses_a_rate_that_is_not_offered() {
    let cases: &[(&[u32], u16)] = &[
        (&[60_000], 165),                   // fixed 60 Hz panel
        (&[60_000, 144_000], 165),          // the old code took 144
        (&[240_000, 120_000, 60_000], 165), // 240 Hz panel with the default profiles
        (&[60_000, 48_000], 0),             // the old agent dropped to 48 on "unknown"
    ];
    for kind in ALL_BACKENDS {
        for &(rates, target) in cases {
            let decision = decide_on(kind, panel(rates, 0), target, &Default::default());
            let Decision::Keep(reason @ KeepReason::NoMatch { .. }) = decision else {
                panic!("{kind:?} {rates:?}: {decision:?}");
            };
            assert!(reason.to_string().contains("60"), "{reason}");
        }
    }
}

#[test]
fn running_nominal_match_is_not_replaced_by_a_closer_one() {
    for kind in ALL_BACKENDS {
        for (current, target) in [(0, 60), (1, 60), (2, 240), (3, 240)] {
            let outputs = panel(&[59_940, 60_000, 239_881, 240_000], current);
            assert_eq!(
                decide_on(kind, outputs, target, &Default::default()),
                Decision::Keep(KeepReason::AlreadyActive),
                "{kind:?}"
            );
        }
    }
}

#[test]
fn a_rate_offered_only_at_a_lower_resolution_is_refused() {
    let modes = [(2560, 1600, 60_000), (1920, 1200, 165_000)];
    for kind in ALL_BACKENDS {
        for allow_nearest_rate in [false, true] {
            let config = DisplayConfig {
                allow_nearest_rate,
                ..Default::default()
            };
            let outputs = vec![output("eDP-1", &modes, 0)];
            assert!(
                matches!(decide_on(kind, outputs, 165, &config), Decision::Keep(_)),
                "{kind:?}"
            );
        }
    }
}

#[test]
fn nearest_rate_needs_explicit_opt_in() {
    let config = DisplayConfig {
        allow_nearest_rate: true,
        ..Default::default()
    };
    for kind in ALL_BACKENDS {
        let decision = decide_on(kind, panel(&[60_000, 144_000], 0), 165, &config);
        assert_eq!(switched_mhz(decision), 144_000);
        // Already as close as it gets, but not reported as satisfied.
        let decision = decide_on(kind, panel(&[60_000, 144_000], 1), 165, &config);
        assert_eq!(decision, Decision::Keep(KeepReason::NearestActive));
    }
}

#[test]
fn panel_selection_handles_hybrid_dual_disabled_and_missing_panels() {
    let modes = [(1920, 1200, 165_000), (1920, 1200, 60_000)];
    let edp1 = output("eDP-1", &modes, 0);
    let mut edp2 = output("eDP-2", &modes, 0);
    edp2.x = 1920;
    let external = output("HDMI-A-1", &[(3840, 2160, 60_000)], 0);
    let disconnected = FakeOutput {
        connected: false,
        enabled: false,
        ..edp2.clone()
    };
    let closed = FakeOutput {
        enabled: false,
        ..edp1.clone()
    };
    for kind in ALL_BACKENDS {
        let decide_60 = |outputs| decide_on(kind, outputs, 60, &Default::default());
        assert_eq!(
            switched_mhz(decide_60(vec![disconnected.clone(), edp1.clone()])),
            60_000
        );
        for (outputs, reason) in [
            (vec![edp1.clone(), edp2.clone()], KeepReason::MultiplePanels),
            (vec![external.clone()], KeepReason::NoInternalPanel),
            (vec![closed.clone(), external.clone()], KeepReason::PanelDisabled),
        ] {
            assert_eq!(decide_60(outputs), Decision::Keep(reason), "{kind:?}");
        }
        // Two outputs showing the same area are mirrored, whatever the tool calls it.
        assert_eq!(
            decide_60(vec![edp1.clone(), external.clone()]),
            Decision::Keep(KeepReason::Mirrored),
            "{kind:?}"
        );
    }
}

#[test]
fn custom_modes_interlaced_modes_and_odd_names_are_left_alone() {
    let kind = DisplayBackendKind::Sway;
    let raw = r#"[{"name":"eDP-1","active":true,"rect":{"x":0,"y":0},
        "current_mode":{"width":1920,"height":1200,"refresh":75000},
        "modes":[{"width":1920,"height":1200,"refresh":60000}]}]"#;
    let outputs = sway::parse(raw).unwrap();
    let decision = decide(&outputs[0], &outputs, 60, &Default::default());
    assert_eq!(decision, Decision::Keep(KeepReason::CustomMode));

    let desktop = FakeDesktop::new(kind, panel(&[60_000, 165_000], 0));
    let mut outputs = query_outputs(kind, &desktop).unwrap();
    outputs[0].modes[1].interlaced = true;
    let decision = decide(&outputs[0], &outputs, 165, &Default::default());
    assert!(matches!(decision, Decision::Keep(KeepReason::NoMatch { .. })));

    outputs[0].name = "eDP-1; exec x".to_string();
    let decision = decide(&outputs[0], &outputs, 60, &Default::default());
    assert_eq!(decision, Decision::Keep(KeepReason::UnsafeName));
}

#[test]
fn internal_panel_names() {
    for name in ["eDP-1", "LVDS-1", "DSI-1"] {
        assert!(is_internal_panel_name(name));
    }
    for name in ["DP-1", "HDMI-A-1", "Writeback-1", "HEADLESS-1"] {
        assert!(!is_internal_panel_name(name));
    }
}
