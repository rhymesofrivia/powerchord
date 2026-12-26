pub mod session;

use std::ffi::OsString;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::MetadataExt;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::Duration;

use powerchord_core::{
    AutomationConfig, ChordId, ChordProfile, DisplayReport, FanCurve, FanMode, KeyboardConfig, MockWorkload,
    SystemSnapshot, ThemeId, UsbOffCharging,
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

/// Responses returned by `powerchordd` as single-line NDJSON.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum IpcResponse {
    Ok { snapshot: Box<SystemSnapshot> },
    Error { message: String },
}

pub const SYSTEM_SOCKET_PATH: &str = "/run/powerchord/powerchord.sock";

fn current_uid() -> u32 {
    std::fs::metadata("/proc/self")
        .map(|m| m.uid())
        .unwrap_or(1000)
}

fn user_runtime_socket_path() -> PathBuf {
    user_socket_path_in(std::env::var_os("XDG_RUNTIME_DIR"), current_uid())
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
    if current_uid() == 0 {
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

/// Sends a single NDJSON request over a Unix Domain Socket and waits for one response line.
pub fn send_request(socket_path: &Path, request: &IpcRequest) -> Result<IpcResponse, IpcError> {
    let mut stream = UnixStream::connect(socket_path)?;
    stream.set_read_timeout(Some(Duration::from_secs(2)))?;
    stream.set_write_timeout(Some(Duration::from_secs(2)))?;

    let mut payload = serde_json::to_string(request)?;
    payload.push('\n');
    stream.write_all(payload.as_bytes())?;
    stream.flush()?;

    let mut reader = BufReader::new(stream);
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
