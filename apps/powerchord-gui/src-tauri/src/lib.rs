use std::sync::atomic::{AtomicBool, AtomicU16, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use powerchord_core::{
    AutomationConfig, ChordId, ChordProfile, DisplayManager, FanCurve, FanMode, HardwareBackend,
    KeyboardConfig, MockNitro16Backend, MockWorkload, PowerChordConfig, SystemSnapshot, ThemeId,
    UsbOffCharging,
};
use powerchord_ipc::{resolve_client_socket_path, send_request, IpcRequest, IpcResponse};
use serde::Serialize;
use tauri::menu::{Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Manager, RunEvent, State, WebviewUrl, WebviewWindowBuilder, WindowEvent};

/// Combined state returned to the Svelte frontend, including connection source.
#[derive(Debug, Clone, Serialize)]
pub struct GuiStateResponse {
    pub snapshot: SystemSnapshot,
    /// `"daemon"` when connected to `powerchordd`, `"embedded"` when running local fallback.
    pub connection: &'static str,
}

pub struct AppState {
    embedded: Arc<Mutex<MockNitro16Backend>>,
    window_open: Arc<AtomicBool>,
    daemon_connected: Arc<AtomicBool>,
    quitting: Arc<AtomicBool>,
    last_applied_hz: Arc<AtomicU16>,
}

impl AppState {
    fn new(initially_open: bool) -> Self {
        let config_path = PowerChordConfig::default_config_path();
        let embedded = Arc::new(Mutex::new(MockNitro16Backend::new(Some(config_path))));
        let window_open = Arc::new(AtomicBool::new(initially_open));
        let daemon_connected = Arc::new(AtomicBool::new(false));
        let quitting = Arc::new(AtomicBool::new(false));
        let last_applied_hz = Arc::new(AtomicU16::new(0));

        let ticker = Arc::clone(&embedded);
        let ticker_win = Arc::clone(&window_open);
        let ticker_daemon = Arc::clone(&daemon_connected);
        thread::spawn(move || loop {
            thread::sleep(Duration::from_secs(1));
            // Pause embedded simulator ticks while window is destroyed or daemon is active.
            if !ticker_win.load(Ordering::Relaxed) || ticker_daemon.load(Ordering::Relaxed) {
                continue;
            }
            if let Ok(mut guard) = ticker.lock() {
                guard.tick();
            }
        });

        Self {
            embedded,
            window_open,
            daemon_connected,
            quitting,
            last_applied_hz,
        }
    }

    fn sync_display_hz_if_needed(&self, snapshot: &SystemSnapshot) {
        if snapshot.is_mock {
            return;
        }
        let target_hz = snapshot.telemetry.active_refresh_hz;
        let prev = self.last_applied_hz.swap(target_hz, Ordering::Relaxed);
        if prev != target_hz && target_hz > 0 {
            thread::spawn(move || {
                let _ = DisplayManager::apply_refresh_rate(target_hz, false);
            });
        }
    }

    fn apply_embedded(&self, request: IpcRequest) -> Result<SystemSnapshot, String> {
        let mut backend = self
            .embedded
            .lock()
            .map_err(|_| "embedded backend mutex poisoned".to_string())?;

        let result = match request {
            IpcRequest::GetSnapshot => Ok(()),
            IpcRequest::SetChord { chord } => backend.set_chord(chord),
            IpcRequest::SetFanMode { mode } => backend.set_fan_mode(mode),
            IpcRequest::SetDgpuTgpLimit { watts } => backend.set_dgpu_tgp_limit(watts),
            IpcRequest::UpdateChordProfile { profile } => backend.update_chord_profile(profile),
            IpcRequest::SetFanCurves {
                chord,
                cpu_curve,
                gpu_curve,
            } => backend.set_fan_curves(chord, cpu_curve, gpu_curve),
            IpcRequest::SetBatteryChargeLimit80 { enabled } => {
                backend.set_battery_charge_limit_80(enabled)
            }
            IpcRequest::SetAutomation { automation } => backend.set_automation(automation),
            IpcRequest::SetKeyboard { keyboard } => backend.set_keyboard(keyboard),
            IpcRequest::SetUsbOffCharging { mode } => backend.set_usb_off_charging(mode),
            IpcRequest::SetLcdOverdrive { enabled } => backend.set_lcd_overdrive(enabled),
            IpcRequest::SetBootSound { enabled } => backend.set_boot_sound(enabled),
            IpcRequest::SetTheme { theme } => backend.set_theme(theme),
            IpcRequest::ReleaseDgpuProcess { pid } => backend.release_dgpu_process(pid),
            IpcRequest::ResetGpuClocks => backend.reset_gpu_clocks(),
            IpcRequest::SetSimHdmi { connected } => backend.set_sim_hdmi(connected),
            IpcRequest::SetSimDiscordHog { enabled } => backend.set_sim_discord_hog(enabled),
            IpcRequest::SetSimAcPower { on_ac } => backend.set_sim_ac_power(on_ac),
            IpcRequest::SetSimWorkload { workload } => backend.set_sim_workload(workload),
        };

        result.map_err(|e| e.to_string())?;
        Ok(backend.snapshot())
    }

    fn dispatch(&self, request: IpcRequest) -> Result<GuiStateResponse, String> {
        let socket = resolve_client_socket_path();
        match send_request(&socket, &request) {
            Ok(IpcResponse::Ok { snapshot }) => {
                self.daemon_connected.store(true, Ordering::Relaxed);
                self.sync_display_hz_if_needed(&snapshot);
                Ok(GuiStateResponse {
                    snapshot: *snapshot,
                    connection: "daemon",
                })
            }
            Ok(IpcResponse::Error { message }) => {
                self.daemon_connected.store(true, Ordering::Relaxed);
                Err(message)
            }
            Err(_) => {
                self.daemon_connected.store(false, Ordering::Relaxed);
                let snapshot = self.apply_embedded(request)?;
                Ok(GuiStateResponse {
                    snapshot,
                    connection: "embedded",
                })
            }
        }
    }
}

#[tauri::command]
fn get_state(state: State<'_, AppState>) -> Result<GuiStateResponse, String> {
    state.dispatch(IpcRequest::GetSnapshot)
}

#[tauri::command]
fn set_chord(state: State<'_, AppState>, chord: ChordId) -> Result<GuiStateResponse, String> {
    state.dispatch(IpcRequest::SetChord { chord })
}

#[tauri::command]
fn set_fan_mode(state: State<'_, AppState>, mode: FanMode) -> Result<GuiStateResponse, String> {
    state.dispatch(IpcRequest::SetFanMode { mode })
}

#[tauri::command]
fn set_dgpu_tgp_limit(state: State<'_, AppState>, watts: u16) -> Result<GuiStateResponse, String> {
    state.dispatch(IpcRequest::SetDgpuTgpLimit { watts })
}

#[tauri::command]
fn update_chord_profile(
    state: State<'_, AppState>,
    profile: ChordProfile,
) -> Result<GuiStateResponse, String> {
    state.dispatch(IpcRequest::UpdateChordProfile { profile })
}

#[tauri::command]
fn set_fan_curves(
    state: State<'_, AppState>,
    chord: ChordId,
    cpu_curve: FanCurve,
    gpu_curve: FanCurve,
) -> Result<GuiStateResponse, String> {
    state.dispatch(IpcRequest::SetFanCurves {
        chord,
        cpu_curve,
        gpu_curve,
    })
}

#[tauri::command]
fn set_battery_charge_limit_80(
    state: State<'_, AppState>,
    enabled: bool,
) -> Result<GuiStateResponse, String> {
    state.dispatch(IpcRequest::SetBatteryChargeLimit80 { enabled })
}

#[tauri::command]
fn set_automation(
    state: State<'_, AppState>,
    automation: AutomationConfig,
) -> Result<GuiStateResponse, String> {
    state.dispatch(IpcRequest::SetAutomation { automation })
}

#[tauri::command]
fn set_keyboard(
    state: State<'_, AppState>,
    keyboard: KeyboardConfig,
) -> Result<GuiStateResponse, String> {
    state.dispatch(IpcRequest::SetKeyboard { keyboard })
}

#[tauri::command]
fn set_usb_off_charging(
    state: State<'_, AppState>,
    mode: UsbOffCharging,
) -> Result<GuiStateResponse, String> {
    state.dispatch(IpcRequest::SetUsbOffCharging { mode })
}

#[tauri::command]
fn set_lcd_overdrive(
    state: State<'_, AppState>,
    enabled: bool,
) -> Result<GuiStateResponse, String> {
    state.dispatch(IpcRequest::SetLcdOverdrive { enabled })
}

#[tauri::command]
fn set_boot_sound(state: State<'_, AppState>, enabled: bool) -> Result<GuiStateResponse, String> {
    state.dispatch(IpcRequest::SetBootSound { enabled })
}

#[tauri::command]
fn set_theme(state: State<'_, AppState>, theme: ThemeId) -> Result<GuiStateResponse, String> {
    state.dispatch(IpcRequest::SetTheme { theme })
}

#[tauri::command]
fn release_dgpu_process(state: State<'_, AppState>, pid: u32) -> Result<GuiStateResponse, String> {
    state.dispatch(IpcRequest::ReleaseDgpuProcess { pid })
}

#[tauri::command]
fn set_sim_hdmi(state: State<'_, AppState>, connected: bool) -> Result<GuiStateResponse, String> {
    state.dispatch(IpcRequest::SetSimHdmi { connected })
}

#[tauri::command]
fn set_sim_discord_hog(
    state: State<'_, AppState>,
    enabled: bool,
) -> Result<GuiStateResponse, String> {
    state.dispatch(IpcRequest::SetSimDiscordHog { enabled })
}

#[tauri::command]
fn set_sim_ac_power(state: State<'_, AppState>, on_ac: bool) -> Result<GuiStateResponse, String> {
    state.dispatch(IpcRequest::SetSimAcPower { on_ac })
}

#[tauri::command]
fn set_sim_workload(
    state: State<'_, AppState>,
    workload: MockWorkload,
) -> Result<GuiStateResponse, String> {
    state.dispatch(IpcRequest::SetSimWorkload { workload })
}

fn attach_window_close_handler(app: &AppHandle, window: &tauri::WebviewWindow) {
    let win_flag = Arc::clone(&app.state::<AppState>().window_open);
    let win_clone = window.clone();
    window.on_window_event(move |event| {
        if let WindowEvent::CloseRequested { api, .. } = event {
            // Destroy WebView instead of hiding so background tray mode uses 0 MB WebView RAM.
            api.prevent_close();
            win_flag.store(false, Ordering::Relaxed);
            let _ = win_clone.destroy();
        }
    });
}

fn show_or_create_main_window(app: &AppHandle) {
    let state = app.state::<AppState>();

    if let Some(window) = app.get_webview_window("main") {
        state.window_open.store(true, Ordering::Relaxed);
        let _ = window.show();
        let _ = window.unminimize();
        let _ = window.set_focus();
        return;
    }

    if let Ok(window) =
        WebviewWindowBuilder::new(app, "main", WebviewUrl::App("index.html".into()))
            .title("PowerChord")
            .inner_size(1160.0, 760.0)
            .min_inner_size(900.0, 620.0)
            .resizable(true)
            .build()
    {
        state.window_open.store(true, Ordering::Relaxed);
        attach_window_close_handler(app, &window);
        let _ = window.set_focus();
    }
}

fn setup_tray(app: &AppHandle) -> tauri::Result<()> {
    let item_low = MenuItem::with_id(app, "mode_low", "Düşük Mod", true, None::<&str>)?;
    let item_medium = MenuItem::with_id(app, "mode_medium", "Orta Mod", true, None::<&str>)?;
    let item_max = MenuItem::with_id(app, "mode_max", "Maksimum Mod", true, None::<&str>)?;
    let item_max_llm =
        MenuItem::with_id(app, "mode_max_llm", "Maksimum (LLM)", true, None::<&str>)?;
    let sep = PredefinedMenuItem::separator(app)?;
    let item_show = MenuItem::with_id(app, "show", "PowerChord'u Göster", true, None::<&str>)?;
    let item_quit = MenuItem::with_id(app, "quit", "Çıkış", true, None::<&str>)?;

    let menu = Menu::with_items(
        app,
        &[
            &item_low,
            &item_medium,
            &item_max,
            &item_max_llm,
            &sep,
            &item_show,
            &item_quit,
        ],
    )?;

    let mut builder = TrayIconBuilder::with_id("powerchord-tray")
        .menu(&menu)
        .tooltip("PowerChord")
        .show_menu_on_left_click(false)
        .on_menu_event(|app, event| {
            let state = app.state::<AppState>();
            match event.id.as_ref() {
                "mode_low" => {
                    let _ = state.dispatch(IpcRequest::SetChord {
                        chord: ChordId::Low,
                    });
                }
                "mode_medium" => {
                    let _ = state.dispatch(IpcRequest::SetChord {
                        chord: ChordId::Medium,
                    });
                }
                "mode_max" => {
                    let _ = state.dispatch(IpcRequest::SetChord {
                        chord: ChordId::Max,
                    });
                }
                "mode_max_llm" => {
                    let _ = state.dispatch(IpcRequest::SetChord {
                        chord: ChordId::MaxLlm,
                    });
                }
                "show" => show_or_create_main_window(app),
                "quit" => {
                    state.quitting.store(true, Ordering::Relaxed);
                    app.exit(0);
                }
                _ => {}
            }
        })
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                show_or_create_main_window(tray.app_handle());
            }
        });

    if let Some(icon) = app.default_window_icon() {
        builder = builder.icon(icon.clone());
    }

    let _tray = builder.build(app)?;
    Ok(())
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let minimized = std::env::args().any(|arg| matches!(arg.as_str(), "--minimized" | "--tray"));
    let app_state = AppState::new(!minimized);
    let mut context = tauri::generate_context!();
    if minimized {
        // Tauri creates configured windows before setup. Skip WebKit entirely.
        context.config_mut().app.windows.retain(|w| w.label != "main");
    }

    let app = tauri::Builder::default()
        .manage(app_state)
        .setup(move |app| {
            if let Some(window) = app.get_webview_window("main") {
                attach_window_close_handler(app.handle(), &window);
            }
            if let Err(err) = setup_tray(app.handle()) {
                if minimized {
                    return Err(err.into());
                }
                eprintln!("PowerChord tray icon could not be initialized: {err}");
            }
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            get_state,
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
        .build(context)
        .expect("error while building PowerChord Tauri application");

    app.run(|app_handle, event| {
        if let RunEvent::ExitRequested { api, .. } = event {
            let state = app_handle.state::<AppState>();
            if !state.quitting.load(Ordering::Relaxed) {
                api.prevent_exit();
            }
        }
    });
}
