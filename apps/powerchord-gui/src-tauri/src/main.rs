mod instance;
mod tray;
mod window_process;

use std::error::Error;
use std::process::ExitCode;
use std::sync::mpsc;

use ksni::TrayMethods;
use powerchord_gui_lib::{tray_english, Daemon};
use tokio::signal::unix::{signal, SignalKind};
use tokio::sync::{mpsc as async_mpsc, watch};
use tray::{DisplayCommand, ProfileStatus, Tray};
use window_process::{WindowEvent, WindowProcess};

async fn run() -> Result<(), Box<dyn Error>> {
    let minimized = std::env::args().any(|arg| matches!(arg.as_str(), "--minimized" | "--tray"));
    let dev_mock = std::env::args().any(|arg| arg == "--dev-mock");
    if minimized && dev_mock {
        return Err("--dev-mock requires a normal window launch".into());
    }
    let daemon = Daemon::from_args(dev_mock)?;
    let token = std::env::var("XDG_ACTIVATION_TOKEN")
        .or_else(|_| std::env::var("DESKTOP_STARTUP_ID"))
        .unwrap_or_default();
    let (activate, mut activation) = async_mpsc::channel(1);
    let Some(_instance) = instance::register(activate.clone(), minimized, dev_mock, &token).await?
    else {
        return Ok(());
    };

    let mut terminate = signal(SignalKind::terminate())?;
    let mut interrupt = signal(SignalKind::interrupt())?;
    let (display, wake) = mpsc::channel();
    let (quit, mut quitting) = async_mpsc::channel(1);
    let (status, mut profile) = watch::channel(ProfileStatus::default());
    let tray = Tray {
        english: tray_english(),
        profile: *profile.borrow(),
        activate: activate.clone(),
        display: display.clone(),
        quit,
        icon: tray::load_icon()?,
    }
    .assume_sni_available(true)
    .spawn()
    .await?;
    tray::spawn_display_session(daemon, wake, status);
    let mut window = None;
    if !minimized {
        show_window(&mut window, dev_mock, &token).await;
    }

    loop {
        tokio::select! {
            Some(token) = activation.recv() => show_window(&mut window, dev_mock, &token).await,
            event = WindowProcess::event(&mut window) => match event {
                WindowEvent::Refresh => {
                    let _ = display.send(DisplayCommand::Refresh);
                    let english = tray_english();
                    tray.update(|tray| tray.english = english).await;
                }
                WindowEvent::Closed(status) => {
                    let retry = window.take().and_then(WindowProcess::unhandled_show);
                    match status {
                        Ok(status) if status.success() => {}
                        Ok(status) => eprintln!("PowerChord window exited: {status}"),
                        Err(error) => eprintln!("PowerChord window could not be reaped: {error}"),
                    }
                    if let Some(token) = retry {
                        show_window(&mut window, dev_mock, &token).await;
                    }
                }
            },
            Ok(()) = profile.changed() => {
                let status = *profile.borrow_and_update();
                tray.update(|tray| tray.profile = status).await;
            }
            _ = quitting.recv() => break,
            _ = terminate.recv() => break,
            _ = interrupt.recv() => break,
        }
    }
    if let Some(window) = window {
        window.stop().await;
    }
    tray.shutdown().await;
    Ok(())
}

async fn show_window(window: &mut Option<WindowProcess>, dev_mock: bool, token: &str) {
    if let Err(error) = WindowProcess::show(window, dev_mock, token).await {
        eprintln!("PowerChord window could not be opened: {error}");
    }
}

// Plasma can deliver a Wayland token during the tray callback's brief retry.
#[tokio::main(flavor = "multi_thread", worker_threads = 2)]
async fn main() -> ExitCode {
    match run().await {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("PowerChord tray: {error}");
            ExitCode::FAILURE
        }
    }
}
