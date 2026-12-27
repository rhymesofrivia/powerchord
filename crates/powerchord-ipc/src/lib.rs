pub mod session;

use std::ffi::OsString;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::Duration;

use powerchord_core::process::effective_uid;
use powerchord_core::{
    AutomationConfig, ChordId, ChordProfile, DisplayReport, FanCurve, FanMode, KeyboardConfig,
    MockWorkload, SystemSnapshot, ThemeId, UsbOffCharging,
};
use serde::{Deserialize, Serialize};
use thiserror::Error;

/// IPC transport and protocol errors.
#[derive(Debug, Error)]
pub enum IpcError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("empty response from daemon")]
    EmptyResponse,
    #[error("daemon returned error: {0}")]
    Remote(String),
    #[error("güvenilmeyen servis: soketi root veya sizin hesabınız değil, uid {0} açmış")]
    UntrustedServer(u32),
}

/// Requests sent from `powerchord-cli` or `powerchord-gui` to `powerchordd`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum IpcRequest {
    GetSnapshot,
    SetChord {
        chord: ChordId,
    },
    SetFanMode {
        mode: FanMode,
    },
    SetDgpuTgpLimit {
        watts: u16,
    },
    UpdateChordProfile {
        profile: ChordProfile,
    },
    SetFanCurves {
        chord: ChordId,
        cpu_curve: FanCurve,
        gpu_curve: FanCurve,
    },
    SetBatteryChargeLimit80 {
        enabled: bool,
    },
    SetAutomation {
        automation: AutomationConfig,
    },
    SetKeyboard {
        keyboard: KeyboardConfig,
    },
    SetUsbOffCharging {
        mode: UsbOffCharging,
    },
    SetLcdOverdrive {
        enabled: bool,
    },
    SetBootSound {
        enabled: bool,
    },
    SetTheme {
        theme: ThemeId,
    },
    ReleaseDgpuProcess {
        pid: u32,
        /// [`DgpuProcess::start_time`](powerchord_core::DgpuProcess) of the process the user chose.
        /// The daemon refuses if `pid` is another process by now, or if a real process is
        /// named without it, as older clients do.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        start_time: Option<u64>,
    },
    /// One-shot repair of a GPU clock lock left by an older version. Added after 0.1.0; older
    /// daemons answer with an "invalid JSON request" error.
    ResetGpuClocks,
    SetSimHdmi {
        connected: bool,
    },
    SetSimDiscordHog {
        enabled: bool,
    },
    SetSimAcPower {
        on_ac: bool,
    },
    SetSimWorkload {
        workload: MockWorkload,
    },
    /// Display mode observed by the user session. Daemons before phase 7 reject it.
    ReportDisplay {
        report: DisplayReport,
    },
}

impl IpcRequest {
    /// Rejects values no backend should store or apply. Runs before any state changes.
    pub fn validate(&self) -> Result<(), String> {
        match self {
            Self::UpdateChordProfile { profile } => {
                profile.cpu_fan_curve.validate()?;
                profile.gpu_fan_curve.validate()?;
                if profile.brightness_pct.is_some_and(|pct| pct > 100) {
                    return Err("ekran parlaklığı %100'ü aşamaz".to_string());
                }
                Ok(())
            }
            Self::SetFanCurves {
                cpu_curve,
                gpu_curve,
                ..
            } => cpu_curve.validate().and_then(|()| gpu_curve.validate()),
            Self::SetKeyboard { keyboard } => keyboard.validate_colors(),
            _ => Ok(()),
        }
    }
}

/// Responses returned by `powerchordd` as single-line NDJSON.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum IpcResponse {
    Ok { snapshot: Box<SystemSnapshot> },
    Error { message: String },
}

/// Far above any real snapshot. Bounds what a misbehaving server can make a client buffer.
const MAX_RESPONSE_BYTES: u64 = 4 * 1024 * 1024;

pub const SYSTEM_SOCKET_PATH: &str = "/run/powerchord/powerchord.sock";

fn user_runtime_socket_path() -> PathBuf {
    user_socket_path_in(std::env::var_os("XDG_RUNTIME_DIR"), effective_uid())
}

fn user_socket_path_in(runtime_dir: Option<OsString>, uid: u32) -> PathBuf {
    match runtime_dir {
        Some(dir) if !dir.is_empty() => PathBuf::from(dir).join("powerchord.sock"),
        _ => PathBuf::from(format!("/tmp/powerchord-{uid}.sock")),
    }
}

/// Resolves the socket path used by `powerchordd` when binding:
/// `POWERCHORD_SOCKET` -> `/run/powerchord/powerchord.sock` (if root) -> `$XDG_RUNTIME_DIR/powerchord.sock`.
pub fn default_daemon_socket_path() -> PathBuf {
    if let Some(override_path) = std::env::var_os("POWERCHORD_SOCKET") {
        if !override_path.is_empty() {
            return PathBuf::from(override_path);
        }
    }
    if effective_uid() == 0 {
        return PathBuf::from(SYSTEM_SOCKET_PATH);
    }
    user_runtime_socket_path()
}

/// Resolves the socket path used by clients (CLI & GUI):
/// `POWERCHORD_SOCKET` -> `/run/powerchord/powerchord.sock` (if it exists) -> `$XDG_RUNTIME_DIR/powerchord.sock`.
pub fn resolve_client_socket_path() -> PathBuf {
    if let Some(override_path) = std::env::var_os("POWERCHORD_SOCKET") {
        if !override_path.is_empty() {
            return PathBuf::from(override_path);
        }
    }
    let system_path = Path::new(SYSTEM_SOCKET_PATH);
    if system_path.exists() {
        return system_path.to_path_buf();
    }
    user_runtime_socket_path()
}

/// Backward-compatible alias resolving the client socket path.
pub fn default_socket_path() -> PathBuf {
    resolve_client_socket_path()
}

/// UID of the process that opened the other end of the socket.
fn peer_uid(stream: &UnixStream) -> io::Result<u32> {
    let mut cred = libc::ucred { pid: 0, uid: 0, gid: 0 };
    let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    // SAFETY: `cred` and `len` are valid for writes and describe a buffer of the right size.
    let rc = unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            (&raw mut cred).cast(),
            &raw mut len,
        )
    };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(cred.uid)
}

/// The fallback socket lives in world-writable `/tmp`, where anyone can create the file first.
fn trust_server(server_uid: u32, own_uid: u32) -> Result<(), IpcError> {
    if server_uid == 0 || server_uid == own_uid {
        Ok(())
    } else {
        Err(IpcError::UntrustedServer(server_uid))
    }
}

/// Sends a single NDJSON request over a Unix Domain Socket and waits for one response line.
pub fn send_request(socket_path: &Path, request: &IpcRequest) -> Result<IpcResponse, IpcError> {
    exchange(&mut connect(socket_path)?, request)
}

/// Verify the daemon snapshot before sending a mutation on the same connection.
/// A daemon restart or socket replacement cannot route the mutation to a different backend.
pub fn send_request_checked(
    socket_path: &Path,
    request: &IpcRequest,
    check: impl Fn(&SystemSnapshot) -> Result<(), String>,
) -> Result<IpcResponse, IpcError> {
    let mut stream = connect(socket_path)?;
    if !matches!(request, IpcRequest::GetSnapshot) {
        match exchange(&mut stream, &IpcRequest::GetSnapshot)? {
            IpcResponse::Ok { snapshot } => check(&snapshot).map_err(IpcError::Remote)?,
            IpcResponse::Error { message } => return Err(IpcError::Remote(message)),
        }
    }
    let response = exchange(&mut stream, request)?;
    if let IpcResponse::Ok { snapshot } = &response {
        check(snapshot).map_err(IpcError::Remote)?;
    }
    Ok(response)
}

fn connect(socket_path: &Path) -> Result<BufReader<UnixStream>, IpcError> {
    let stream = UnixStream::connect(socket_path)?;
    trust_server(peer_uid(&stream)?, effective_uid())?;
    stream.set_read_timeout(Some(Duration::from_secs(2)))?;
    stream.set_write_timeout(Some(Duration::from_secs(2)))?;

    Ok(BufReader::new(stream))
}

fn exchange(
    stream: &mut BufReader<UnixStream>,
    request: &IpcRequest,
) -> Result<IpcResponse, IpcError> {
    let mut payload = serde_json::to_string(request)?;
    payload.push('\n');
    stream.get_mut().write_all(payload.as_bytes())?;
    stream.get_mut().flush()?;

    let mut reader = stream.take(MAX_RESPONSE_BYTES);
    let mut line = String::new();
    let bytes = reader.read_line(&mut line)?;
    if bytes == 0 {
        return Err(IpcError::EmptyResponse);
    }
    let response: IpcResponse = serde_json::from_str(&line)?;
    Ok(response)
}

#[cfg(test)]
mod tests {
    use super::*;
    use powerchord_core::{HardwareBackend, MockNitro16Backend};
    use std::os::unix::net::UnixListener;
    use std::thread;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn ndjson_round_trip_over_unix_socket() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let socket_path = std::env::temp_dir().join(format!("powerchord-ipc-test-{nanos}.sock"));
        let _ = std::fs::remove_file(&socket_path);

        let listener = UnixListener::bind(&socket_path).unwrap();
        let server = thread::spawn(move || {
            let mut backend = MockNitro16Backend::in_memory();
            for stream in listener.incoming().take(2) {
                let mut stream = stream.unwrap();
                let mut line = String::new();
                BufReader::new(stream.try_clone().unwrap())
                    .read_line(&mut line)
                    .unwrap();
                let req: IpcRequest = serde_json::from_str(&line).unwrap();
                let resp = match req {
                    IpcRequest::SetChord { chord } => match backend.set_chord(chord) {
                        Ok(()) => IpcResponse::Ok {
                            snapshot: Box::new(backend.snapshot()),
                        },
                        Err(err) => IpcResponse::Error {
                            message: err.to_string(),
                        },
                    },
                    _ => IpcResponse::Ok {
                        snapshot: Box::new(backend.snapshot()),
                    },
                };
                let mut out = serde_json::to_string(&resp).unwrap();
                out.push('\n');
                stream.write_all(out.as_bytes()).unwrap();
            }
        });

        let resp1 = send_request(
            &socket_path,
            &IpcRequest::SetChord {
                chord: ChordId::MaxLlm,
            },
        )
        .unwrap();
        match resp1 {
            IpcResponse::Ok { snapshot } => assert_eq!(snapshot.active_chord, ChordId::MaxLlm),
            IpcResponse::Error { message } => panic!("unexpected error: {message}"),
        }

        let resp2 = send_request(&socket_path, &IpcRequest::GetSnapshot).unwrap();
        match resp2 {
            IpcResponse::Ok { snapshot } => assert_eq!(snapshot.active_chord, ChordId::MaxLlm),
            IpcResponse::Error { message } => panic!("unexpected error: {message}"),
        }

        server.join().unwrap();
        let _ = std::fs::remove_file(&socket_path);
    }

    #[test]
    fn process_start_time_is_optional_on_the_wire() {
        let old = r#"{"cmd":"release_dgpu_process","pid":7}"#;
        let request: IpcRequest = serde_json::from_str(old).unwrap();
        assert_eq!(request, IpcRequest::ReleaseDgpuProcess { pid: 7, start_time: None });
        assert_eq!(serde_json::to_string(&request).unwrap(), old);
        let new = r#"{"cmd":"release_dgpu_process","pid":7,"start_time":99}"#;
        let request: IpcRequest = serde_json::from_str(new).unwrap();
        assert_eq!(request, IpcRequest::ReleaseDgpuProcess { pid: 7, start_time: Some(99) });
        let process = r#"{"pid":7,"name":"game","vram_mb":1,"note":""}"#;
        let process: powerchord_core::DgpuProcess = serde_json::from_str(process).unwrap();
        assert_eq!(process.start_time, None);
    }

    #[test]
    fn snapshots_from_older_daemons_and_profiles_from_older_clients_still_parse() {
        let mut backend = MockNitro16Backend::in_memory();
        let mut old = serde_json::to_value(backend.snapshot()).unwrap();
        old.as_object_mut().unwrap().remove("controls");
        let snapshot: SystemSnapshot = serde_json::from_value(old).unwrap();
        assert!(snapshot.controls.controls.is_empty());

        let mut profile = serde_json::to_value(snapshot.config.active_profile()).unwrap();
        profile.as_object_mut().unwrap().remove("dgpu_tgp_user_set");
        let request = serde_json::json!({ "cmd": "update_chord_profile", "profile": profile });
        let IpcRequest::UpdateChordProfile { profile } = serde_json::from_value(request).unwrap()
        else {
            panic!("wrong request");
        };
        backend.update_chord_profile(profile).unwrap();
    }

    #[test]
    fn keyboard_capabilities_keep_absence_and_explicit_false_distinct() {
        let mut snapshot = MockNitro16Backend::in_memory().snapshot();
        snapshot.capabilities.has_keyboard_timeout = Some(false);
        let mut wire = serde_json::to_value(IpcResponse::Ok {
            snapshot: Box::new(snapshot),
        })
        .unwrap();
        let caps = wire["snapshot"]["capabilities"].as_object_mut().unwrap();
        assert_eq!(caps.remove("has_keyboard_effects"), Some(true.into()));
        assert_eq!(caps.get("has_keyboard_timeout"), Some(&false.into()));

        let response: IpcResponse = serde_json::from_value(wire.clone()).unwrap();
        assert_eq!(serde_json::to_value(response).unwrap(), wire);
    }

    #[test]
    fn only_root_or_the_same_user_may_serve() {
        assert!(trust_server(0, 1000).is_ok());
        assert!(trust_server(1000, 1000).is_ok());
        assert!(matches!(trust_server(1001, 1000), Err(IpcError::UntrustedServer(1001))));
        assert!(trust_server(1000, 0).is_err());

        let (left, _right) = UnixStream::pair().unwrap();
        assert_eq!(peer_uid(&left).unwrap(), effective_uid());
    }

    #[test]
    fn validation_accepts_defaults_and_rejects_unusable_values() {
        for chord in ChordId::ALL {
            let profile = ChordProfile::default_for(chord);
            assert_eq!(IpcRequest::UpdateChordProfile { profile }.validate(), Ok(()));
        }
        let mut profile = ChordProfile::default_for(ChordId::Max);
        profile.gpu_fan_curve.points.clear();
        assert!(IpcRequest::UpdateChordProfile { profile }.validate().is_err());
        assert!(IpcRequest::SetFanCurves {
            chord: ChordId::Max,
            cpu_curve: FanCurve::new(vec![], 3),
            gpu_curve: FanCurve::default_gpu(),
        }
        .validate()
        .is_err());

        let mut keyboard = KeyboardConfig::default();
        assert_eq!(IpcRequest::SetKeyboard { keyboard: keyboard.clone() }.validate(), Ok(()));
        keyboard.zones[2] = "#38bdf8,0\n".to_string();
        assert!(IpcRequest::SetKeyboard { keyboard }.validate().is_err());
    }

    #[test]
    fn socket_path_respects_env_override() {
        // Test helper using pure inputs to avoid process-wide env races across threads.
        let prev = std::env::var_os("POWERCHORD_SOCKET");
        std::env::set_var("POWERCHORD_SOCKET", "/tmp/custom-powerchord-test.sock");
        assert_eq!(
            default_daemon_socket_path(),
            PathBuf::from("/tmp/custom-powerchord-test.sock")
        );
        assert_eq!(
            resolve_client_socket_path(),
            PathBuf::from("/tmp/custom-powerchord-test.sock")
        );
        match prev {
            Some(v) => std::env::set_var("POWERCHORD_SOCKET", v),
            None => std::env::remove_var("POWERCHORD_SOCKET"),
        }
    }

    #[test]
    fn user_socket_path_works_with_and_without_a_runtime_dir() {
        assert_eq!(
            user_socket_path_in(Some("/run/user/1000".into()), 1000),
            PathBuf::from("/run/user/1000/powerchord.sock")
        );
        // Containers, CI and non-logind sessions leave the variable unset or empty.
        for runtime_dir in [None, Some(OsString::new())] {
            assert_eq!(
                user_socket_path_in(runtime_dir, 1234),
                PathBuf::from("/tmp/powerchord-1234.sock")
            );
        }
    }
}
