use std::path::{Path, PathBuf};

use powerchord_core::{ChordId, SystemSnapshot};
use powerchord_ipc::{
    resolve_client_socket_path, send_request_checked, IpcError, IpcRequest, IpcResponse,
};
use serde::Serialize;

#[derive(Debug, Serialize)]
pub struct GuiStateResponse {
    pub snapshot: SystemSnapshot,
}

#[derive(Debug, Serialize)]
#[serde(tag = "kind", content = "message", rename_all = "snake_case")]
pub enum GuiError {
    Connection(String),
    Rejected(String),
}

#[derive(Clone)]
pub struct Daemon {
    mock_socket: Option<PathBuf>,
}

impl Daemon {
    pub fn from_args(dev_mock: bool) -> Result<Self, &'static str> {
        let mock_socket = if dev_mock {
            if !cfg!(feature = "dev-mock") {
                return Err("--dev-mock requires a developer build");
            }
            Some(std::env::var_os("POWERCHORD_SOCKET")
                .map(PathBuf::from)
                .filter(|path| path.is_absolute())
                .ok_or("--dev-mock requires an absolute POWERCHORD_SOCKET for a private mock daemon")?)
        } else {
            None
        };
        Ok(Self { mock_socket })
    }
}

pub const TRAY_PROFILES: [ChordId; 4] =
    [ChordId::Low, ChordId::Medium, ChordId::MaxLlm, ChordId::Max];

pub fn tray_locale_path() -> Option<PathBuf> {
    Some(dirs::config_dir()?.join("co.syndice.powerchord/tray-locale"))
}

pub fn tray_english() -> bool {
    tray_locale_path()
        .and_then(|path| std::fs::read_to_string(path).ok())
        .is_some_and(|raw| is_english_locale(&raw))
}

fn is_english_locale(raw: &str) -> bool {
    raw.trim() == "en"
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

impl Daemon {
    pub fn exchange(&self, request: &IpcRequest) -> Result<IpcResponse, IpcError> {
        if let Some(socket) = &self.mock_socket {
            exchange(socket, true, request)
        } else {
            exchange(&resolve_client_socket_path(), false, request)
        }
    }

    pub fn dispatch(&self, request: IpcRequest) -> Result<GuiStateResponse, GuiError> {
        match self.exchange(&request) {
            Ok(IpcResponse::Ok { snapshot }) => Ok(GuiStateResponse {
                snapshot: show_observed_refresh(*snapshot),
            }),
            Ok(IpcResponse::Error { message }) if !matches!(request, IpcRequest::GetSnapshot) => {
                Err(GuiError::Rejected(message))
            }
            Ok(IpcResponse::Error { message }) => Err(GuiError::Connection(message)),
            Err(error) => Err(GuiError::Connection(error.to_string())),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use powerchord_core::display::{
        DisplayBackendKind, DisplayReport, DisplaySyncStatus, ObservedMode,
    };
    use powerchord_core::{HardwareBackend, MockNitro16Backend, MockWorkload};
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::net::{UnixListener, UnixStream};
    use std::thread;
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
        let state = Daemon {
            mock_socket: Some(socket.0.clone()),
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
