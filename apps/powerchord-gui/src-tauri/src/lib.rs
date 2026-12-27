mod instance;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Mutex};
use std::thread;

use powerchord_core::{
    AutomationConfig, ChordId, ChordProfile, FanCurve, FanMode, KeyboardConfig, MockWorkload,
    SystemSnapshot, ThemeId, UsbOffCharging,
};
use powerchord_ipc::session::{DisplaySessionClient, POLL_INTERVAL};
use powerchord_ipc::{
    resolve_client_socket_path, send_request_checked, IpcError, IpcRequest, IpcResponse,
};
use serde::Serialize;
use tauri::menu::{CheckMenuItem, Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Manager, RunEvent, WebviewUrl, WebviewWindowBuilder, WindowEvent};

#[derive(Debug, Serialize)]
pub struct GuiStateResponse {
    pub snapshot: SystemSnapshot,
}

#[derive(Debug, Serialize)]
#[serde(tag = "kind", content = "message", rename_all = "snake_case")]
enum GuiError {
    Connection(String),
    Rejected(String),
}

pub struct AppState {
    dev_mock_socket: Option<PathBuf>,
    quitting: AtomicBool,
    /// Wakes the display session thread when a write can change the active display policy.
    display_nudge: mpsc::Sender<()>,
}

/// The frontend shows `active_refresh_hz` as the panel's current rate, but the daemon sends the
/// requested one there. Replaces it with the observed rate. Without an observation it becomes 0:
/// "0 Hz" is plainly not a measurement, whereas the requested rate would look like one. The
/// simulated panel always follows the profile.
fn show_observed_refresh(mut snapshot: SystemSnapshot) -> SystemSnapshot {
    if !snapshot.is_mock {
        let display = snapshot.telemetry.display.as_ref();
        snapshot.telemetry.active_refresh_hz = display
            .and_then(|display| display.observed_hz())
            .unwrap_or(0);
    }
    snapshot
}

fn exchange(socket: &Path, mock: bool, request: &IpcRequest) -> Result<IpcResponse, IpcError> {
    if !mock
        && matches!(
            request,
            IpcRequest::SetSimHdmi { .. }
                | IpcRequest::SetSimDiscordHog { .. }
                | IpcRequest::SetSimAcPower { .. }
                | IpcRequest::SetSimWorkload { .. }
        )
    {
        return Err(IpcError::Remote(
            "Simulation requires the developer mock session".into(),
        ));
    }
    send_request_checked(socket, request, |snapshot| {
        if snapshot.is_mock != mock {
            return Err(if mock {
                "The developer session requires a mock daemon".into()
            } else {
                "The desktop app requires a real PowerChord daemon".into()
            });
        }
        if snapshot.read_only
            && !matches!(
                request,
                IpcRequest::GetSnapshot | IpcRequest::ReportDisplay { .. }
            )
        {
            return Err("The PowerChord daemon is read-only".into());
        }
        Ok(())
    })
}

impl AppState {
    fn exchange(&self, request: &IpcRequest) -> Result<IpcResponse, IpcError> {
        if let Some(socket) = &self.dev_mock_socket {
            exchange(socket, true, request)
        } else {
            exchange(&resolve_client_socket_path(), false, request)
        }
    }

    fn dispatch(&self, request: IpcRequest) -> Result<GuiStateResponse, GuiError> {
        match self.exchange(&request) {
            Ok(IpcResponse::Ok { snapshot }) => {
                if !matches!(request, IpcRequest::GetSnapshot) {
                    let _ = self.display_nudge.send(());
                }
                Ok(GuiStateResponse {
                    snapshot: show_observed_refresh(*snapshot),
                })
            }
            Ok(IpcResponse::Error { message }) if !matches!(request, IpcRequest::GetSnapshot) => {
                Err(GuiError::Rejected(message))
            }
            Ok(IpcResponse::Error { message }) => Err(GuiError::Connection(message)),
            Err(error) => {
                if !matches!(request, IpcRequest::GetSnapshot) {
                    let _ = self.display_nudge.send(());
                }
                Err(GuiError::Connection(error.to_string()))
            }
        }
    }
}

/// Polls even with the window closed so the tray follows daemon availability.
fn spawn_display_session(app: AppHandle, wake: mpsc::Receiver<()>) {
    thread::spawn(move || {
        let mut client = DisplaySessionClient::for_desktop(move |request| {
            let reply = app.state::<AppState>().exchange(request);
            if matches!(request, IpcRequest::GetSnapshot) {
                sync_tray_status(&app, TrayProfileStatus::from_reply(&reply));
            }
            reply
        });
        loop {
            client.step();
            match wake.recv_timeout(POLL_INTERVAL) {
                Ok(()) => while wake.try_recv().is_ok() {},
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
        }
    });
}

async fn dispatch_async(
    app: AppHandle,
    request: IpcRequest,
) -> Result<GuiStateResponse, GuiError> {
    tauri::async_runtime::spawn_blocking(move || {
        let result = app.state::<AppState>().dispatch(request);
        sync_tray_from_dispatch(&app, &result);
        result
    })
    .await
    .map_err(|error| GuiError::Connection(error.to_string()))?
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

fn attach_window_close_handler(window: &tauri::WebviewWindow) {
    let win_clone = window.clone();
    window.on_window_event(move |event| {
        if let WindowEvent::CloseRequested { api, .. } = event {
            // Destroy WebView instead of hiding so background tray mode uses 0 MB WebView RAM.
            api.prevent_close();
            let _ = win_clone.destroy();
        }
    });
}

fn show_or_create_main_window(app: &AppHandle) {
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.unminimize();
        let _ = window.show();
        let _ = window.set_focus();
        return;
    }

    match WebviewWindowBuilder::new(app, "main", WebviewUrl::App("index.html".into()))
        .title("PowerChord")
        .inner_size(1160.0, 760.0)
        .min_inner_size(900.0, 620.0)
        .resizable(true)
        .build()
    {
        Ok(window) => {
            if app.try_state::<TrayItems>().is_some() {
                attach_window_close_handler(&window);
            }
            let _ = window.set_focus();
        }
        Err(err) => eprintln!("PowerChord window could not be opened: {err}"),
    }
}

const TRAY_PROFILES: [(ChordId, &str); 4] = [
    (ChordId::Low, "mode_low"),
    (ChordId::Medium, "mode_medium"),
    (ChordId::MaxLlm, "mode_max_llm"),
    (ChordId::Max, "mode_max"),
];

const TRAY_ACTIONS: [(&str, &str, &str); 2] = [
    ("show", "PowerChord'u Göster", "Show PowerChord"),
    ("quit", "Çıkış", "Quit"),
];

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct TrayProfileStatus {
    active: Option<ChordId>,
    writable: bool,
}

impl TrayProfileStatus {
    fn from_snapshot(snapshot: &SystemSnapshot) -> Self {
        Self {
            active: Some(snapshot.active_chord),
            writable: !snapshot.read_only,
        }
    }

    fn from_reply(reply: &Result<IpcResponse, IpcError>) -> Self {
        match reply {
            Ok(IpcResponse::Ok { snapshot }) => Self::from_snapshot(snapshot),
            _ => Self::default(),
        }
    }
}

struct TrayItems {
    profiles: Vec<CheckMenuItem<tauri::Wry>>,
    actions: Vec<MenuItem<tauri::Wry>>,
    status: Mutex<TrayProfileStatus>,
}

impl TrayItems {
    fn apply_profiles(&self, status: TrayProfileStatus) {
        for (item, (chord, _)) in self.profiles.iter().zip(TRAY_PROFILES) {
            let _ = item.set_checked(status.active == Some(chord));
            let _ = item.set_enabled(status.writable);
        }
    }
}

fn sync_tray_status(app: &AppHandle, status: TrayProfileStatus) {
    let Some(items) = app.try_state::<TrayItems>() else {
        return;
    };
    {
        let mut current = items.status.lock().unwrap_or_else(|e| e.into_inner());
        if *current == status {
            return;
        }
        *current = status;
    }
    let handle = app.clone();
    let _ = app.run_on_main_thread(move || {
        if let Some(items) = handle.try_state::<TrayItems>() {
            let latest = *items.status.lock().unwrap_or_else(|e| e.into_inner());
            items.apply_profiles(latest);
        }
    });
}

fn sync_tray_from_dispatch(app: &AppHandle, result: &Result<GuiStateResponse, GuiError>) {
    match result {
        Ok(res) => sync_tray_status(app, TrayProfileStatus::from_snapshot(&res.snapshot)),
        Err(GuiError::Connection(_)) => sync_tray_status(app, TrayProfileStatus::default()),
        Err(GuiError::Rejected(_)) => {}
    }
}

fn profile_name(chord: ChordId, english: bool) -> &'static str {
    if english {
        chord.display_name_en()
    } else {
        chord.display_name_tr()
    }
}

fn is_english_locale(raw: &str) -> bool {
    raw.trim() == "en"
}

// Mirror the WebView preference for --tray launches that never start WebKit.
fn tray_english(app: &AppHandle) -> bool {
    app.path()
        .app_config_dir()
        .ok()
        .and_then(|dir| std::fs::read_to_string(dir.join("tray-locale")).ok())
        .is_some_and(|raw| is_english_locale(&raw))
}

#[tauri::command]
fn set_tray_language(app: AppHandle, english: bool) -> Result<(), String> {
    if tray_english(&app) != english {
        let dir = app.path().app_config_dir().map_err(|e| e.to_string())?;
        std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        std::fs::write(dir.join("tray-locale"), if english { "en" } else { "tr" })
            .map_err(|e| e.to_string())?;
    }
    if let Some(items) = app.try_state::<TrayItems>() {
        for (item, (chord, _)) in items.profiles.iter().zip(TRAY_PROFILES) {
            item.set_text(profile_name(chord, english))
                .map_err(|e| e.to_string())?;
        }
        for (item, (_, tr, en)) in items.actions.iter().zip(TRAY_ACTIONS) {
            item.set_text(if english { en } else { tr })
                .map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}

fn setup_tray(app: &AppHandle) -> tauri::Result<()> {
    let english = tray_english(app);
    let profiles = TRAY_PROFILES
        .into_iter()
        .map(|(chord, id)| {
            CheckMenuItem::with_id(
                app,
                id,
                profile_name(chord, english),
                false,
                false,
                None::<&str>,
            )
        })
        .collect::<tauri::Result<Vec<_>>>()?;
    let actions = TRAY_ACTIONS
        .into_iter()
        .map(|(id, tr, en)| {
            MenuItem::with_id(app, id, if english { en } else { tr }, true, None::<&str>)
        })
        .collect::<tauri::Result<Vec<_>>>()?;
    let menu = Menu::new(app)?;
    for item in &profiles {
        menu.append(item)?;
    }
    menu.append(&PredefinedMenuItem::separator(app)?)?;
    for item in &actions {
        menu.append(item)?;
    }

    let mut builder = TrayIconBuilder::with_id("powerchord-tray")
        .menu(&menu)
        .tooltip("PowerChord")
        .show_menu_on_left_click(false)
        .on_menu_event(|app, event| {
            let state = app.state::<AppState>();
            match event.id.as_ref() {
                id if id.starts_with("mode_") => {
                    let Some((chord, _)) = TRAY_PROFILES.into_iter().find(|(_, key)| *key == id)
                    else {
                        return;
                    };
                    let Some(items) = app.try_state::<TrayItems>() else {
                        return;
                    };
                    // Native check items toggle on activation. Restore the daemon-confirmed state
                    // immediately and let the next snapshot decide which profile is selected.
                    let status = *items.status.lock().unwrap_or_else(|e| e.into_inner());
                    items.apply_profiles(status);
                    if !status.writable || status.active == Some(chord) {
                        return;
                    }
                    let app = app.clone();
                    tauri::async_runtime::spawn_blocking(move || {
                        let state = app.state::<AppState>();
                        let result = state.dispatch(IpcRequest::SetChord { chord });
                        sync_tray_from_dispatch(&app, &result);
                        if let Err(error) = result {
                            eprintln!("PowerChord tray profile change failed: {error:?}");
                            let _ = state.display_nudge.send(());
                        }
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
    app.manage(TrayItems {
        profiles,
        actions,
        status: Mutex::default(),
    });
    Ok(())
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let minimized = std::env::args().any(|arg| matches!(arg.as_str(), "--minimized" | "--tray"));
    let dev_mock = std::env::args().any(|arg| arg == "--dev-mock");
    let dev_mock_socket = dev_mock.then(|| {
        assert!(
            cfg!(feature = "dev-mock") && !minimized,
            "--dev-mock requires a developer build and a normal window launch"
        );
        std::env::var_os("POWERCHORD_SOCKET")
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
            .expect("--dev-mock requires an absolute POWERCHORD_SOCKET for a private mock daemon")
    });
    let (activate, activation) = mpsc::sync_channel(1);
    let result = tauri::async_runtime::block_on(instance::register(activate, minimized, dev_mock));
    let _instance = match result {
        Ok(Some(connection)) => connection,
        Ok(None) => return,
        Err(error) => {
            eprintln!("PowerChord could not register on the desktop session bus: {error}");
            std::process::exit(1);
        }
    };
    let (display_nudge, wake) = mpsc::channel();
    let app_state = AppState {
        dev_mock_socket,
        quitting: AtomicBool::new(false),
        display_nudge,
    };
    let mut context = tauri::generate_context!();
    if minimized {
        // Tauri creates configured windows before setup. Skip WebKit entirely.
        context
            .config_mut()
            .app
            .windows
            .retain(|w| w.label != "main");
    }

    let app = tauri::Builder::default()
        .manage(app_state)
        .setup(move |app| {
            match setup_tray(app.handle()) {
                Ok(()) => {
                    if let Some(window) = app.get_webview_window("main") {
                        attach_window_close_handler(&window);
                    }
                }
                Err(err) if minimized => return Err(err.into()),
                Err(err) => eprintln!("PowerChord tray icon could not be initialized: {err}"),
            }
            let handle = app.handle().clone();
            thread::spawn(move || {
                while activation.recv().is_ok() {
                    let app = handle.clone();
                    let _ = handle.run_on_main_thread(move || show_or_create_main_window(&app));
                }
            });
            spawn_display_session(app.handle().clone(), wake);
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
        .build(context)
        .expect("error while building PowerChord Tauri application");

    app.run(|app_handle, event| {
        if let RunEvent::ExitRequested { api, .. } = event {
            let state = app_handle.state::<AppState>();
            if app_handle.try_state::<TrayItems>().is_some()
                && !state.quitting.load(Ordering::Relaxed)
            {
                api.prevent_exit();
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use powerchord_core::display::{
        DisplayBackendKind, DisplayReport, DisplaySyncStatus, ObservedMode,
    };
    use powerchord_core::{HardwareBackend, MockNitro16Backend};
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::net::{UnixListener, UnixStream};
    use std::time::Duration;

    struct TestSocket(PathBuf);

    impl TestSocket {
        fn new(name: &str) -> Self {
            let path =
                std::env::temp_dir().join(format!("pc-gui-{name}-{}.sock", std::process::id()));
            Self(path)
        }

        fn listen(&self) -> UnixListener {
            UnixListener::bind(&self.0).unwrap()
        }
    }

    impl Drop for TestSocket {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }

    fn accept(listener: &UnixListener) -> BufReader<UnixStream> {
        let (stream, _) = listener.accept().unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        BufReader::new(stream)
    }

    fn read_request(stream: &mut BufReader<UnixStream>) -> Option<IpcRequest> {
        let mut line = String::new();
        if stream.read_line(&mut line).unwrap() == 0 {
            return None;
        }
        Some(serde_json::from_str(&line).unwrap())
    }

    fn reply(stream: &mut BufReader<UnixStream>, response: IpcResponse) {
        serde_json::to_writer(stream.get_mut(), &response).unwrap();
        stream.get_mut().write_all(b"\n").unwrap();
    }

    fn snapshot_reply(mock: bool) -> IpcResponse {
        let mut snapshot = MockNitro16Backend::in_memory().snapshot();
        snapshot.is_mock = mock;
        IpcResponse::Ok {
            snapshot: Box::new(snapshot),
        }
    }

    #[test]
    fn tray_tracks_the_daemon_profile_even_when_changes_are_disabled() {
        assert_eq!(
            TRAY_PROFILES.map(|(chord, _)| chord),
            [ChordId::Low, ChordId::Medium, ChordId::MaxLlm, ChordId::Max,]
        );
        let IpcResponse::Ok { mut snapshot } = snapshot_reply(false) else {
            unreachable!();
        };
        snapshot.active_chord = ChordId::MaxLlm;
        snapshot.read_only = true;
        let status = TrayProfileStatus::from_reply(&Ok(IpcResponse::Ok { snapshot }));
        assert_eq!(status.active, Some(ChordId::MaxLlm));
        assert!(!status.writable);
        assert_eq!(
            TrayProfileStatus::from_reply(&Err(IpcError::EmptyResponse)),
            TrayProfileStatus::default()
        );
    }

    #[test]
    fn tray_locale_trims_trailing_whitespace() {
        assert!(is_english_locale("en"));
        assert!(is_english_locale("en\n"));
        assert!(!is_english_locale("tr"));
        assert!(!is_english_locale("tr\n"));
        assert!(!is_english_locale(""));
    }

    #[test]
    fn production_rejects_mock_reads_and_never_sends_a_write_to_it() {
        let socket = TestSocket::new("mock-rejection");
        let listener = socket.listen();
        let server = thread::spawn(move || {
            for _ in 0..2 {
                let mut stream = accept(&listener);
                assert_eq!(read_request(&mut stream), Some(IpcRequest::GetSnapshot));
                reply(&mut stream, snapshot_reply(true));
                assert_eq!(read_request(&mut stream), None);
            }
        });
        for request in [
            IpcRequest::GetSnapshot,
            IpcRequest::SetChord {
                chord: ChordId::Low,
            },
        ] {
            let error = exchange(&socket.0, false, &request).unwrap_err();
            assert!(error
                .to_string()
                .contains("requires a real PowerChord daemon"));
        }
        server.join().unwrap();
    }

    #[test]
    fn production_rejects_each_simulation_command_before_connecting() {
        let socket = TestSocket::new("simulation-commands");
        for request in [
            IpcRequest::SetSimHdmi { connected: true },
            IpcRequest::SetSimDiscordHog { enabled: true },
            IpcRequest::SetSimAcPower { on_ac: true },
            IpcRequest::SetSimWorkload {
                workload: MockWorkload::Gaming,
            },
        ] {
            assert!(matches!(
                exchange(&socket.0, false, &request),
                Err(IpcError::Remote(message))
                    if message == "Simulation requires the developer mock session"
            ));
        }
    }

    #[test]
    fn production_reports_transport_failure_then_reads_a_live_snapshot_on_reconnect() {
        let socket = TestSocket::new("reconnect");
        assert!(exchange(&socket.0, false, &IpcRequest::GetSnapshot).is_err());
        let change = IpcRequest::SetChord {
            chord: ChordId::Max,
        };
        assert!(exchange(&socket.0, false, &change).is_err());
        let listener = socket.listen();
        let server = thread::spawn(move || {
            let mut stream = accept(&listener);
            assert_eq!(read_request(&mut stream), Some(IpcRequest::GetSnapshot));
            reply(&mut stream, snapshot_reply(false));
            assert_eq!(
                read_request(&mut stream),
                Some(IpcRequest::SetChord {
                    chord: ChordId::Max
                })
            );
            drop(stream); // The original connection disappears before it confirms the write.

            let mut stream = accept(&listener);
            assert_eq!(read_request(&mut stream), Some(IpcRequest::GetSnapshot));
            reply(&mut stream, snapshot_reply(false));
            assert_eq!(read_request(&mut stream), None);
        });
        assert!(matches!(
            exchange(&socket.0, false, &change),
            Err(IpcError::EmptyResponse)
        ));
        assert!(
            matches!(exchange(&socket.0, false, &IpcRequest::GetSnapshot),
            Ok(IpcResponse::Ok { snapshot }) if !snapshot.is_mock)
        );
        server.join().unwrap();
    }

    #[test]
    fn explicit_developer_session_can_use_mock_ipc_but_has_no_offline_fallback() {
        let socket = TestSocket::new("mock-opt-in");
        let listener = socket.listen();
        let (display_nudge, _) = mpsc::channel();
        let state = AppState {
            dev_mock_socket: Some(socket.0.clone()),
            quitting: AtomicBool::new(false),
            display_nudge,
        };
        let server = thread::spawn(move || {
            let mut stream = accept(&listener);
            assert_eq!(read_request(&mut stream), Some(IpcRequest::GetSnapshot));
            reply(&mut stream, snapshot_reply(true));
            assert_eq!(
                read_request(&mut stream),
                Some(IpcRequest::SetSimHdmi { connected: true })
            );
            reply(&mut stream, snapshot_reply(true));
        });
        assert!(
            state
                .dispatch(IpcRequest::SetSimHdmi { connected: true })
                .unwrap()
                .snapshot
                .is_mock
        );
        server.join().unwrap();
        assert!(matches!(
            state.dispatch(IpcRequest::GetSnapshot),
            Err(GuiError::Connection(_))
        ));
        assert!(matches!(
            state.dispatch(IpcRequest::SetSimHdmi { connected: false }),
            Err(GuiError::Connection(_))
        ));
    }

    fn shown_hz(snapshot: &SystemSnapshot) -> u16 {
        show_observed_refresh(snapshot.clone())
            .telemetry
            .active_refresh_hz
    }

    #[test]
    fn frontend_gets_the_observed_rate_and_never_the_request() {
        let mut backend = MockNitro16Backend::in_memory();
        backend.set_chord(ChordId::Max).unwrap();
        assert_eq!(shown_hz(&backend.snapshot()), 165, "simulated panel");

        let mut snapshot = backend.snapshot();
        snapshot.is_mock = false;
        assert_eq!(shown_hz(&snapshot), 0, "nobody reported yet");
        snapshot.telemetry.display.as_mut().unwrap().report = Some(DisplayReport {
            backend: DisplayBackendKind::KdeKscreen,
            requested_hz: 165,
            status: DisplaySyncStatus::Kept,
            reason: None,
            selected_mhz: None,
            observed: Some(ObservedMode {
                connector: "eDP-1".to_string(),
                mode_id: "1".to_string(),
                width: 2560,
                height: 1600,
                refresh_mhz: 239_881,
            }),
            variable_refresh: None,
            available_mhz: Vec::new(),
        });
        assert_eq!(shown_hz(&snapshot), 240);
        snapshot.telemetry.display = None;
        assert_eq!(shown_hz(&snapshot), 0, "daemon before phase 7");
    }
}
