use std::error::Error;
use std::io::{self, BufRead, BufReader, Write};
use std::os::fd::AsFd;
use std::os::unix::net::UnixStream;
use std::process::ExitCode;
use std::thread;
use std::time::Duration;

use gtk::prelude::*;
use powerchord_core::{
    AutomationConfig, ChordId, ChordProfile, FanCurve, FanMode, KeyboardConfig, MockWorkload,
    ThemeId, UsbOffCharging,
};
use powerchord_gui_lib::{tray_english, tray_locale_path, Daemon, GuiError, GuiStateResponse};
use powerchord_ipc::IpcRequest;
use tauri::{AppHandle, Manager};

struct AppState {
    daemon: Daemon,
    tray: UnixStream,
}

impl AppState {
    fn refresh_tray(&self) {
        // One byte wakes the display session and refreshes the saved menu language.
        let _ = (&self.tray).write_all(b"r");
    }
}

async fn dispatch_async(app: AppHandle, request: IpcRequest) -> Result<GuiStateResponse, GuiError> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AppState>();
        let refresh = !matches!(request, IpcRequest::GetSnapshot);
        let result = state.daemon.dispatch(request);
        if refresh && !matches!(result, Err(GuiError::Rejected(_))) {
            state.refresh_tray();
        }
        result
    })
    .await
    .map_err(|error| GuiError::Connection(error.to_string()))?
}

#[tauri::command]
fn set_tray_language(app: AppHandle, english: bool) -> Result<(), String> {
    if tray_english() != english {
        let path = tray_locale_path().ok_or("PowerChord config directory is unavailable")?;
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        }
        std::fs::write(path, if english { "en" } else { "tr" }).map_err(|e| e.to_string())?;
        app.state::<AppState>().refresh_tray();
    }
    Ok(())
}

#[tauri::command]
async fn get_state(app: AppHandle) -> Result<GuiStateResponse, GuiError> {
    dispatch_async(app, IpcRequest::GetSnapshot).await
}

#[tauri::command]
async fn set_chord(app: AppHandle, chord: ChordId) -> Result<GuiStateResponse, GuiError> {
    dispatch_async(app, IpcRequest::SetChord { chord }).await
}

#[tauri::command]
async fn set_fan_mode(app: AppHandle, mode: FanMode) -> Result<GuiStateResponse, GuiError> {
    dispatch_async(app, IpcRequest::SetFanMode { mode }).await
}

#[tauri::command]
async fn set_dgpu_tgp_limit(app: AppHandle, watts: u16) -> Result<GuiStateResponse, GuiError> {
    dispatch_async(app, IpcRequest::SetDgpuTgpLimit { watts }).await
}

#[tauri::command]
async fn update_chord_profile(
    app: AppHandle,
    profile: ChordProfile,
) -> Result<GuiStateResponse, GuiError> {
    dispatch_async(app, IpcRequest::UpdateChordProfile { profile }).await
}

#[tauri::command]
async fn set_fan_curves(
    app: AppHandle,
    chord: ChordId,
    cpu_curve: FanCurve,
    gpu_curve: FanCurve,
) -> Result<GuiStateResponse, GuiError> {
    dispatch_async(
        app,
        IpcRequest::SetFanCurves {
            chord,
            cpu_curve,
            gpu_curve,
        },
    )
    .await
}

#[tauri::command]
async fn set_battery_charge_limit_80(
    app: AppHandle,
    enabled: bool,
) -> Result<GuiStateResponse, GuiError> {
    dispatch_async(app, IpcRequest::SetBatteryChargeLimit80 { enabled }).await
}

#[tauri::command]
async fn set_automation(
    app: AppHandle,
    automation: AutomationConfig,
) -> Result<GuiStateResponse, GuiError> {
    dispatch_async(app, IpcRequest::SetAutomation { automation }).await
}

#[tauri::command]
async fn set_keyboard(
    app: AppHandle,
    keyboard: KeyboardConfig,
) -> Result<GuiStateResponse, GuiError> {
    dispatch_async(app, IpcRequest::SetKeyboard { keyboard }).await
}

#[tauri::command]
async fn set_usb_off_charging(
    app: AppHandle,
    mode: UsbOffCharging,
) -> Result<GuiStateResponse, GuiError> {
    dispatch_async(app, IpcRequest::SetUsbOffCharging { mode }).await
}

#[tauri::command]
async fn set_lcd_overdrive(app: AppHandle, enabled: bool) -> Result<GuiStateResponse, GuiError> {
    dispatch_async(app, IpcRequest::SetLcdOverdrive { enabled }).await
}

#[tauri::command]
async fn set_boot_sound(app: AppHandle, enabled: bool) -> Result<GuiStateResponse, GuiError> {
    dispatch_async(app, IpcRequest::SetBootSound { enabled }).await
}

#[tauri::command]
async fn set_theme(app: AppHandle, theme: ThemeId) -> Result<GuiStateResponse, GuiError> {
    dispatch_async(app, IpcRequest::SetTheme { theme }).await
}

#[tauri::command]
async fn release_dgpu_process(
    app: AppHandle,
    pid: u32,
    start_time: Option<u64>,
) -> Result<GuiStateResponse, GuiError> {
    dispatch_async(app, IpcRequest::ReleaseDgpuProcess { pid, start_time }).await
}

#[tauri::command]
async fn set_sim_hdmi(app: AppHandle, connected: bool) -> Result<GuiStateResponse, GuiError> {
    dispatch_async(app, IpcRequest::SetSimHdmi { connected }).await
}

#[tauri::command]
async fn set_sim_discord_hog(app: AppHandle, enabled: bool) -> Result<GuiStateResponse, GuiError> {
    dispatch_async(app, IpcRequest::SetSimDiscordHog { enabled }).await
}

#[tauri::command]
async fn set_sim_ac_power(app: AppHandle, on_ac: bool) -> Result<GuiStateResponse, GuiError> {
    dispatch_async(app, IpcRequest::SetSimAcPower { on_ac }).await
}

#[tauri::command]
async fn set_sim_workload(
    app: AppHandle,
    workload: MockWorkload,
) -> Result<GuiStateResponse, GuiError> {
    dispatch_async(app, IpcRequest::SetSimWorkload { workload }).await
}

fn show_window(app: &AppHandle, activation_token: &str) {
    let Some(window) = app.get_webview_window("main") else {
        return;
    };
    let Ok(gtk) = window.gtk_window() else {
        return;
    };
    if gtk.in_destruction() {
        return;
    }
    if !activation_token.is_empty() {
        gtk.set_startup_id(activation_token);
    }
    gtk.deiconify();
    gtk.present();
    // Confirm on the GTK thread so Show can be retried if this window closed first.
    let _ = (&app.state::<AppState>().tray).write_all(b"a");
}

fn listen_to_tray(app: AppHandle, tray: UnixStream) {
    thread::spawn(move || {
        let mut reader = BufReader::new(tray);
        let mut request = String::new();
        loop {
            request.clear();
            match reader.read_line(&mut request) {
                Ok(0) | Err(_) => break,
                Ok(_) => {
                    if let Ok(token) = serde_json::from_str::<String>(&request) {
                        let handle = app.clone();
                        let _ = app.run_on_main_thread(move || show_window(&handle, &token));
                    }
                }
            }
        }
        // The socket is closed when the tray quits or dies, including SIGKILL.
        app.exit(0);
    });
}

fn run() -> Result<(), Box<dyn Error>> {
    let tray = UnixStream::from(io::stdin().as_fd().try_clone_to_owned()?);
    tray.peer_addr()
        .map_err(|_| "Launch the window using powerchord-gui")?;
    tray.set_write_timeout(Some(Duration::from_millis(100)))?;
    let control = tray.try_clone()?;
    let dev_mock = std::env::args().any(|arg| arg == "--dev-mock");
    let daemon = Daemon::from_args(dev_mock)?;
    // Keep the Wayland app ID and X11 class matched to powerchord.desktop.
    gtk::glib::set_prgname(Some("powerchord-gui"));
    let app = tauri::Builder::default()
        .manage(AppState { daemon, tray })
        .setup(move |app| {
            listen_to_tray(app.handle().clone(), control);
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            get_state,
            set_tray_language,
            set_chord,
            set_fan_mode,
            set_dgpu_tgp_limit,
            update_chord_profile,
            set_fan_curves,
            set_battery_charge_limit_80,
            set_automation,
            set_keyboard,
            set_usb_off_charging,
            set_lcd_overdrive,
            set_boot_sound,
            set_theme,
            release_dgpu_process,
            set_sim_hdmi,
            set_sim_discord_hog,
            set_sim_ac_power,
            set_sim_workload,
        ])
        .build(tauri::generate_context!())?;
    app.run(|_, _| {});
    Ok(())
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("PowerChord window: {error}");
            ExitCode::FAILURE
        }
    }
}
