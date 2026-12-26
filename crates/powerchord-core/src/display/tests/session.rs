use std::time::{Duration, Instant};

use crate::display::DisplayBackendKind::*;
use crate::display::{
    CommandRunner, CommandSpec, DesktopSession, DisplayBackendKind, SystemRunner,
};

fn detect(env: &[(&str, &str)]) -> DesktopSession {
    DesktopSession::detect(|key| {
        env.iter()
            .find(|(name, _)| *name == key)
            .map(|(_, value)| value.to_string())
    })
}

#[test]
fn exactly_the_running_desktop_is_chosen() {
    let cases: &[(&[(&str, &str)], DisplayBackendKind)] = &[
        (&[("XDG_CURRENT_DESKTOP", "KDE")], KdeKscreen),
        (&[("XDG_CURRENT_DESKTOP", "KDE"), ("XDG_SESSION_TYPE", "x11")], KdeKscreen),
        // Leaked from a nested or previous session.
        (&[("XDG_CURRENT_DESKTOP", "KDE"), ("HYPRLAND_INSTANCE_SIGNATURE", "x")], KdeKscreen),
        (&[("XDG_CURRENT_DESKTOP", "Hyprland"), ("XDG_SESSION_TYPE", "wayland")], Hyprland),
        (&[("XDG_CURRENT_DESKTOP", "sway:wlroots")], Sway),
        (&[("SWAYSOCK", "/run/x"), ("WAYLAND_DISPLAY", "wayland-1"), ("DISPLAY", ":0")], Sway),
        (&[("HYPRLAND_INSTANCE_SIGNATURE", "x"), ("WAYLAND_DISPLAY", "wayland-1")], Hyprland),
        (&[("XDG_CURRENT_DESKTOP", "XFCE"), ("XDG_SESSION_TYPE", "x11")], X11Xrandr),
        (&[("XDG_CURRENT_DESKTOP", "GNOME"), ("XDG_SESSION_TYPE", "x11")], X11Xrandr),
        (&[("DISPLAY", ":0")], X11Xrandr),
    ];
    for (env, kind) in cases {
        assert_eq!(detect(env), DesktopSession::Supported(*kind), "{env:?}");
    }
}

#[test]
fn unsupported_desktops_say_so_by_name() {
    let session = detect(&[
        ("XDG_CURRENT_DESKTOP", "GNOME"),
        ("XDG_SESSION_TYPE", "wayland"),
        ("DISPLAY", ":0"),
    ]);
    assert_eq!(session, DesktopSession::Unsupported("GNOME".to_string()));
    assert!(session.unsupported_reason().contains("GNOME"));
    for env in [&[][..], &[("XDG_SESSION_TYPE", "tty")][..]] {
        assert_eq!(detect(env), DesktopSession::Unsupported(String::new()));
    }
}

#[test]
fn system_runner_reports_output_missing_tools_and_timeouts() {
    let runner = SystemRunner::default();
    let output = runner
        .run(&CommandSpec::new("sh", ["-c", "echo out; echo err >&2; exit 3"]))
        .unwrap();
    assert_eq!((output.success, output.stdout.trim(), output.stderr.trim()), (false, "out", "err"));

    let err = runner
        .run(&CommandSpec::new("powerchord-no-such-tool", ["-j"]))
        .unwrap_err();
    assert!(err.contains("bulunamadı"), "{err}");

    // The background child keeps the pipes open after the shell is killed.
    let started = Instant::now();
    let err = SystemRunner::with_timeout(Duration::from_millis(50))
        .run(&CommandSpec::new("sh", ["-c", "tail -f /dev/null & wait"]))
        .unwrap_err();
    assert!(err.contains("zaman aşımı"), "{err}");
    assert!(started.elapsed() < Duration::from_secs(4));
}

/// Marks the processes a test starts, so that they can be found in /proc afterwards.
fn processes_running(marker: &str) -> usize {
    std::fs::read_dir("/proc")
        .unwrap()
        .flatten()
        .filter_map(|entry| std::fs::read(entry.path().join("cmdline")).ok())
        .filter(|cmdline| String::from_utf8_lossy(cmdline).contains(marker))
        .count()
}

fn threads_waiting_for(prefix: &str) -> usize {
    std::fs::read_dir("/proc/self/task")
        .unwrap()
        .flatten()
        .filter_map(|entry| std::fs::read_to_string(entry.path().join("comm")).ok())
        .filter(|comm| comm.starts_with(prefix))
        .count()
}

#[test]
fn helpers_that_inherit_stdout_neither_block_nor_leak() {
    let marker = format!("/dev/null/powerchord-helper-{}", std::process::id());
    // The tool exits at once; its helper keeps both pipes open.
    let script = format!("echo done; tail -F {marker} 2>&1 & echo $! >/dev/null");
    std::thread::Builder::new()
        .name("pc-leak".to_string())
        .spawn(move || {
            let output = SystemRunner::default()
                .run(&CommandSpec::new("sh", ["-c", &script]))
                .unwrap();
            assert!(output.success);
            assert!(output.stdout.contains("done"), "{output:?}");
        })
        .unwrap()
        .join()
        .unwrap();
    // Killed processes and joined threads stay in /proc for a moment.
    let deadline = Instant::now() + Duration::from_secs(5);
    while processes_running(&marker) + threads_waiting_for("pc-leak") > 0 {
        assert!(Instant::now() < deadline, "helper or reader thread is still there");
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn endless_output_is_cut_off() {
    let err = SystemRunner::default()
        .run(&CommandSpec::new("sh", ["-c", "yes"]))
        .unwrap_err();
    assert!(err.contains("çok uzun"), "{err}");
}
