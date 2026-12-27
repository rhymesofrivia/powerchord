//! Bounded NDJSON request handling on the Unix socket.

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use powerchord_core::process::runs_entirely_as;
use powerchord_core::{ChordId, HardwareBackend, SystemSnapshot};
use powerchord_ipc::{IpcRequest, IpcResponse};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::{watch, Mutex};
use tokio::time::{timeout, Instant};
use tracing::{debug, error, info, warn};

use crate::auth::{required_access, Access, Authorizer};

pub type SharedBackend = Arc<Mutex<Box<dyn HardwareBackend>>>;

const ACCEPT_RETRY: Duration = Duration::from_millis(100);
const ACCEPT_EXHAUSTION_GRACE: Duration = Duration::from_secs(5);

#[derive(Debug, Clone)]
pub struct Limits {
    /// A profile update with two maximum-size fan curves is about 3 KiB.
    pub request_bytes: usize,
    /// Totals exclude root, so unprivileged clients cannot lock an administrator out.
    pub clients: usize,
    pub clients_per_user: usize,
    /// Time allowed for one complete request line, including waiting for it to begin.
    pub idle: Duration,
    pub write: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            request_bytes: 64 * 1024,
            clients: 64,
            clients_per_user: 16,
            idle: Duration::from_secs(60),
            write: Duration::from_secs(5),
        }
    }
}

/// The part of the backend state that D-Bus clients are notified about.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChordState {
    pub active: ChordId,
    pub held: bool,
}

impl ChordState {
    pub fn of(backend: &dyn HardwareBackend) -> Self {
        Self {
            active: backend.snapshot().active_chord,
            held: backend.chord_hold_active(),
        }
    }
}

/// State shared by the socket server, the D-Bus bridge and the ticker.
pub struct Daemon {
    pub backend: SharedBackend,
    pub auth: Authorizer,
    pub chord: watch::Sender<ChordState>,
    limits: Limits,
    clients: StdMutex<HashMap<u32, usize>>,
    logged_warnings: StdMutex<Vec<String>>,
}

impl Daemon {
    pub fn new(backend: Box<dyn HardwareBackend>, auth: Authorizer, limits: Limits) -> Arc<Self> {
        let snapshot = backend.snapshot();
        for note in snapshot.config.storage_notes() {
            info!("{note}");
        }
        let (chord, _) = watch::channel(ChordState::of(backend.as_ref()));
        let daemon = Self {
            backend: Arc::new(Mutex::new(backend)),
            auth,
            chord,
            limits,
            clients: StdMutex::default(),
            logged_warnings: StdMutex::default(),
        };
        daemon.log_storage_warnings(&snapshot);
        Arc::new(daemon)
    }

    /// Call after anything that may have changed the active chord, while still holding the lock.
    pub fn publish(&self, backend: &dyn HardwareBackend) {
        let state = ChordState::of(backend);
        self.chord.send_if_modified(|current| std::mem::replace(current, state) != state);
    }

    pub async fn tick(&self) {
        let snapshot = {
            let mut backend = self.backend.lock().await;
            backend.tick();
            self.publish(backend.as_ref());
            backend.snapshot()
        };
        self.log_storage_warnings(&snapshot);
    }

    fn log_storage_warnings(&self, snapshot: &SystemSnapshot) {
        let current = snapshot.config.storage_warnings();
        let mut logged = self.logged_warnings.lock().unwrap();
        for warning in current.iter().filter(|warning| !logged.contains(warning)) {
            warn!("{warning}");
        }
        *logged = current;
    }

    pub async fn serve(self: Arc<Self>, listener: UnixListener) -> std::io::Result<()> {
        let mut exhausted_since = None;
        loop {
            match listener.accept().await {
                Ok((stream, _)) => {
                    exhausted_since = None;
                    self.accept(stream);
                }
                Err(err) => {
                    if matches!(err.raw_os_error(), Some(libc::EMFILE | libc::ENFILE)) {
                        if exhausted_since.is_none() {
                            error!("accept error: {err}");
                        }
                        if exhausted_since.get_or_insert_with(Instant::now).elapsed()
                            >= ACCEPT_EXHAUSTION_GRACE
                        {
                            return Err(err);
                        }
                    } else {
                        exhausted_since = None;
                        error!("accept error: {err}");
                    }
                    tokio::time::sleep(ACCEPT_RETRY).await;
                }
            }
        }
    }

    fn accept(self: &Arc<Self>, stream: UnixStream) {
        let uid = match stream.peer_cred() {
            Ok(cred) => cred.uid(),
            Err(err) => return warn!("peer credentials unavailable: {err}"),
        };
        match ClientSlot::take(self, uid) {
            Some(slot) => {
                tokio::spawn(async move { slot.daemon.handle_client(stream, uid).await });
            }
            None => debug!(uid, "connection limit reached"),
        }
    }

    async fn handle_client(&self, stream: UnixStream, uid: u32) {
        let (read_half, mut write_half) = stream.into_split();
        let mut reader = BufReader::new(read_half);
        loop {
            let read = read_line(&mut reader, self.limits.request_bytes);
            let (response, last) = match timeout(self.limits.idle, read).await {
                Ok(Ok(Line::Complete(line))) if line.trim_ascii().is_empty() => continue,
                Ok(Ok(Line::Complete(line))) => (self.answer(uid, &line).await, false),
                Ok(Ok(Line::TooLong)) => {
                    let limit = self.limits.request_bytes;
                    (denied(format!("istek {limit} bayt sınırını aşıyor")), true)
                }
                Ok(Ok(Line::End)) => return,
                Ok(Err(err)) => return debug!(uid, "client read error: {err}"),
                Err(_) => return debug!(uid, "client idle for too long"),
            };
            let mut json = match serde_json::to_vec(&response) {
                Ok(json) => json,
                Err(err) => return error!("failed to serialize response: {err}"),
            };
            json.push(b'\n');
            match timeout(self.limits.write, write_half.write_all(&json)).await {
                Ok(Ok(())) if !last => {}
                Ok(Ok(())) => return,
                Ok(Err(err)) => return debug!(uid, "failed to write response: {err}"),
                Err(_) => return debug!(uid, "client does not read its responses"),
            }
        }
    }

    /// The backend lock is taken only here, after the request is complete and authorized, and
    /// is released before anything is written back.
    async fn answer(&self, uid: u32, line: &[u8]) -> IpcResponse {
        let request: IpcRequest = match serde_json::from_slice(line) {
            Ok(request) => request,
            Err(err) => return denied(format!("invalid JSON request: {err}")),
        };
        let authorized = self.auth.is_authorized(uid).await;
        let access = required_access(&request);
        if access != Access::Read && !authorized {
            return denied(format!(
                "yetkisiz istemci (uid={uid}): ayar değiştirmek için etkin bir yerel oturum gerekir"
            ));
        }
        if let Err(reason) = request.validate() {
            return denied(reason);
        }
        let mut response = {
            let mut backend = self.backend.lock().await;
            let response = match (access, request) {
                (Access::OwnProcess, IpcRequest::ReleaseDgpuProcess { pid, start_time })
                    if uid != 0 =>
                {
                    let released = backend
                        .confirm_dgpu_process(pid, start_time)
                        .and_then(|()| backend.release_dgpu_process_for(pid, uid));
                    crate::respond(backend.as_ref(), released)
                }
                (_, request) => crate::apply_request(backend.as_mut(), request),
            };
            self.publish(backend.as_ref());
            response
        };
        if let IpcResponse::Ok { snapshot } = &mut response {
            if !authorized {
                redact(snapshot);
            } else if uid != 0 && !snapshot.is_mock {
                for process in &mut snapshot.telemetry.dgpu_processes {
                    process.releasable &= runs_entirely_as(Path::new("/proc"), process.pid, uid);
                }
            }
        }
        response
    }
}

fn denied(message: String) -> IpcResponse {
    IpcResponse::Error { message }
}

/// Sensor values stay visible. Anything naming other users' processes or files does not. Free
/// text can contain both, so it is dropped as a whole.
///
/// `read_only` tells the display session client not to switch modes for a user without a session.
fn redact(snapshot: &mut SystemSnapshot) {
    snapshot.read_only = true;
    let telemetry = &mut snapshot.telemetry;
    telemetry.dgpu_processes.clear();
    telemetry.dgpu_wake_reasons.clear();
    if let Some(report) = telemetry.display.as_mut().and_then(|d| d.report.as_mut()) {
        report.reason = None;
    }
    if let Some(sensors) = &mut telemetry.sensors {
        sensors.fan_control.reason = None;
    }
    for control in &mut snapshot.controls.controls {
        control.reason = None;
    }
    telemetry.warnings = vec![
        "Sınırlı görünüm: etkin yerel oturumunuz olmadığı için süreç bilgileri gizlendi, \
         ayarlar değiştirilemez."
            .to_string(),
    ];
}

/// Counts a connection for as long as it is open.
struct ClientSlot {
    daemon: Arc<Daemon>,
    uid: u32,
}

impl ClientSlot {
    fn take(daemon: &Arc<Daemon>, uid: u32) -> Option<Self> {
        let mut clients = daemon.clients.lock().unwrap();
        let total: usize = clients.iter().filter(|(uid, _)| **uid != 0).map(|(_, n)| n).sum();
        let own = clients.get(&uid).copied().unwrap_or(0);
        let limits = &daemon.limits;
        if uid != 0 && (total >= limits.clients || own >= limits.clients_per_user) {
            return None;
        }
        *clients.entry(uid).or_default() += 1;
        drop(clients);
        Some(Self {
            daemon: Arc::clone(daemon),
            uid,
        })
    }
}

impl Drop for ClientSlot {
    fn drop(&mut self) {
        let mut clients = self.daemon.clients.lock().unwrap();
        if let Some(count) = clients.get_mut(&self.uid) {
            *count -= 1;
            if *count == 0 {
                clients.remove(&self.uid);
            }
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Line {
    Complete(Vec<u8>),
    TooLong,
    End,
}

async fn read_line<R: AsyncBufRead + Unpin>(reader: &mut R, max: usize) -> std::io::Result<Line> {
    let mut line = Vec::new();
    // One byte beyond the limit tells "exactly full" from "too long".
    reader.take(max as u64 + 1).read_until(b'\n', &mut line).await?;
    Ok(match line.len() {
        0 => Line::End,
        length if length > max => Line::TooLong,
        _ => Line::Complete(line),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::testing::FakeSessions;
    use powerchord_core::control::ControlState;
    use powerchord_core::{FanCurve, KeyboardConfig, MockNitro16Backend, RgbEffect};
    use tokio::task::JoinHandle;

    const DAEMON: u32 = 0;
    const ALICE: u32 = 1000;
    const BOB: u32 = 1001;

    fn daemon(sessions: &FakeSessions, limits: Limits) -> Arc<Daemon> {
        let auth = Authorizer::new(DAEMON, Box::new(sessions.clone()));
        Daemon::new(Box::new(MockNitro16Backend::in_memory()), auth, limits)
    }

    async fn ask(daemon: &Daemon, uid: u32, request: &IpcRequest) -> IpcResponse {
        daemon.answer(uid, &serde_json::to_vec(request).unwrap()).await
    }

    fn snapshot(response: IpcResponse) -> SystemSnapshot {
        match response {
            IpcResponse::Ok { snapshot } => *snapshot,
            IpcResponse::Error { message } => panic!("{message}"),
        }
    }

    fn is_denied(response: &IpcResponse) -> bool {
        matches!(response, IpcResponse::Error { message } if message.contains("yetkisiz"))
    }

    fn connect(daemon: &Arc<Daemon>, uid: u32) -> (UnixStream, JoinHandle<()>) {
        let (client, server) = UnixStream::pair().unwrap();
        let daemon = Arc::clone(daemon);
        (client, tokio::spawn(async move { daemon.handle_client(server, uid).await }))
    }

    #[tokio::test]
    async fn every_kind_of_mutation_is_denied_without_a_session() {
        let daemon = daemon(&FakeSessions::default(), Limits::default());
        let before = snapshot(ask(&daemon, DAEMON, &IpcRequest::GetSnapshot).await);
        let requests = [
            r#"{"cmd":"set_chord","chord":"low"}"#,
            r#"{"cmd":"set_fan_mode","mode":"max"}"#,
            r#"{"cmd":"set_dgpu_tgp_limit","watts":60}"#,
            r#"{"cmd":"set_battery_charge_limit80","enabled":false}"#,
            r#"{"cmd":"set_boot_sound","enabled":true}"#,
            r#"{"cmd":"set_theme","theme":"daylight"}"#,
            r#"{"cmd":"release_dgpu_process","pid":1}"#,
            r#"{"cmd":"set_sim_hdmi","connected":true}"#,
        ];
        for request in requests {
            let response = daemon.answer(ALICE, request.as_bytes()).await;
            assert!(is_denied(&response), "{request}: {response:?}");
        }
        let after = snapshot(ask(&daemon, DAEMON, &IpcRequest::GetSnapshot).await);
        assert_eq!(before, after);
    }

    #[test]
    fn explanations_are_hidden_from_other_users() {
        let mut snapshot = MockNitro16Backend::in_memory().snapshot();
        let secret = || Some("/home/alice/secret".to_string());
        snapshot.telemetry.warnings.extend(secret());
        snapshot.telemetry.sensors.as_mut().unwrap().fan_control.reason = secret();
        let control = ControlState { reason: secret(), ..ControlState::default() };
        snapshot.controls.controls.push(control);
        redact(&mut snapshot);
        let text = serde_json::to_string(&snapshot).unwrap();
        assert!(!text.contains("secret"), "{text}");
    }

    #[tokio::test]
    async fn control_follows_the_active_session_between_requests() {
        let sessions = FakeSessions::with(&[ALICE]);
        let daemon = daemon(&sessions, Limits::default());
        let low = IpcRequest::SetChord { chord: ChordId::Low };
        let max = IpcRequest::SetChord { chord: ChordId::Max };
        assert_eq!(snapshot(ask(&daemon, ALICE, &low).await).active_chord, ChordId::Low);
        assert!(is_denied(&ask(&daemon, BOB, &max).await));

        *sessions.active.lock().unwrap() = [BOB].into(); // fast user switching
        assert!(is_denied(&ask(&daemon, ALICE, &max).await));
        assert_eq!(snapshot(ask(&daemon, BOB, &max).await).active_chord, ChordId::Max);
    }

    #[tokio::test]
    async fn other_users_do_not_see_process_names() {
        let daemon = daemon(&FakeSessions::with(&[ALICE]), Limits::default());
        let full = snapshot(ask(&daemon, ALICE, &IpcRequest::GetSnapshot).await);
        assert!(!full.telemetry.dgpu_processes.is_empty());
        let limited = snapshot(ask(&daemon, BOB, &IpcRequest::GetSnapshot).await);
        assert!(limited.telemetry.dgpu_processes.is_empty());
        assert!(limited.telemetry.dgpu_wake_reasons.is_empty());
        assert!(limited.read_only && !full.read_only, "a session agent must not act on it");
        assert_eq!(limited.telemetry.cpu_temp_c, full.telemetry.cpu_temp_c);
        let text = serde_json::to_string(&limited).unwrap();
        assert!(!text.contains("Discord"), "{text}");
    }

    #[tokio::test]
    async fn a_release_must_name_the_listed_process() {
        let daemon = daemon(&FakeSessions::with(&[ALICE]), Limits::default());
        let full = snapshot(ask(&daemon, ALICE, &IpcRequest::GetSnapshot).await);
        let pid = full.telemetry.dgpu_processes[0].pid;
        for uid in [DAEMON, ALICE] {
            let stale = IpcRequest::ReleaseDgpuProcess { pid, start_time: Some(1) };
            assert!(matches!(ask(&daemon, uid, &stale).await, IpcResponse::Error { .. }));
        }
        // Simulated processes have no start time.
        let shown = IpcRequest::ReleaseDgpuProcess { pid, start_time: None };
        let after = snapshot(ask(&daemon, ALICE, &shown).await);
        assert!(after.telemetry.dgpu_processes.is_empty());
    }

    #[tokio::test]
    async fn invalid_values_are_rejected_before_the_backend() {
        let daemon = daemon(&FakeSessions::default(), Limits::default());
        let request = IpcRequest::SetFanCurves {
            chord: ChordId::Max,
            cpu_curve: FanCurve::new(vec![], 3),
            gpu_curve: FanCurve::default_gpu(),
        };
        assert!(matches!(ask(&daemon, DAEMON, &request).await, IpcResponse::Error { .. }));
        let after = snapshot(ask(&daemon, DAEMON, &IpcRequest::GetSnapshot).await);
        assert_eq!(after.config.profile(ChordId::Max).cpu_fan_curve, FanCurve::default_cpu());
    }

    #[tokio::test]
    async fn keyboard_requests_keep_zone_order_and_require_a_valid_local_request() {
        let daemon = daemon(&FakeSessions::with(&[ALICE]), Limits::default());
        let mut keyboard = KeyboardConfig {
            zones: [
                "112233".into(),
                "#BB4400".into(),
                "#22AA11".into(),
                "445566".into(),
            ],
            brightness: 101,
            effect: RgbEffect::Breathing,
            timeout_30s: false,
        };
        let request = IpcRequest::SetKeyboard {
            keyboard: keyboard.clone(),
        };
        assert!(is_denied(&ask(&daemon, BOB, &request).await));
        let saved = snapshot(ask(&daemon, ALICE, &request).await)
            .config
            .keyboard;
        assert_eq!(saved.zones, ["#112233", "#bb4400", "#22aa11", "#445566"]);
        assert_eq!(saved.brightness, 100);
        assert_eq!(saved.effect, RgbEffect::Breathing);
        assert!(!saved.timeout_30s);

        keyboard.zones[3] = "red".into();
        let response = ask(&daemon, ALICE, &IpcRequest::SetKeyboard { keyboard }).await;
        assert!(matches!(response, IpcResponse::Error { .. }));
        assert_eq!(
            snapshot(ask(&daemon, ALICE, &IpcRequest::GetSnapshot).await)
                .config
                .keyboard,
            saved
        );
    }

    #[tokio::test]
    async fn line_length_is_bounded() {
        for (input, expected) in [
            (&b"1234\n"[..], Line::Complete(b"1234\n".to_vec())),
            (b"12345\n", Line::TooLong),
            (b"123456789", Line::TooLong),
            (b"12", Line::Complete(b"12".to_vec())),
            (b"", Line::End),
        ] {
            assert_eq!(read_line(&mut BufReader::new(input), 5).await.unwrap(), expected);
        }
    }

    #[tokio::test]
    async fn oversize_request_gets_an_error_and_is_disconnected() {
        let limits = Limits { request_bytes: 100, ..Limits::default() };
        let daemon = daemon(&FakeSessions::default(), limits);
        let (mut client, _task) = connect(&daemon, ALICE);
        client.write_all(&[b'x'; 101]).await.unwrap();
        let mut response = String::new();
        client.read_to_string(&mut response).await.unwrap();
        assert!(response.contains("sınırını aşıyor"), "{response}");
    }

    #[tokio::test]
    async fn stalled_client_neither_blocks_others_nor_stays_connected() {
        let limits = Limits { idle: Duration::from_millis(50), ..Limits::default() };
        let daemon = daemon(&FakeSessions::default(), limits);
        let (mut stalled, task) = connect(&daemon, ALICE);
        stalled.write_all(br#"{"cmd":"get_snap"#).await.unwrap();

        let (mut client, _task) = connect(&daemon, BOB);
        client.write_all(b"\n{\"cmd\":\"get_snapshot\"}\n").await.unwrap();
        let mut line = String::new();
        BufReader::new(&mut client).read_line(&mut line).await.unwrap();
        assert!(line.starts_with(r#"{"status":"ok""#), "{line}");

        task.await.unwrap();
    }

    #[tokio::test]
    async fn client_that_never_reads_does_not_hold_the_backend() {
        let limits = Limits { write: Duration::from_millis(50), ..Limits::default() };
        let daemon = daemon(&FakeSessions::default(), limits);
        let (mut client, task) = connect(&daemon, ALICE);
        let requests = "{\"cmd\":\"get_snapshot\"}\n".repeat(500);
        let _ = client.write_all(requests.as_bytes()).await;
        task.await.unwrap();
        assert!(daemon.backend.try_lock().is_ok());
    }

    #[tokio::test]
    async fn connections_are_limited_per_user_and_in_total() {
        let limits = Limits { clients: 3, clients_per_user: 2, ..Limits::default() };
        let daemon = daemon(&FakeSessions::default(), limits);
        let first = ClientSlot::take(&daemon, ALICE).unwrap();
        let _second = ClientSlot::take(&daemon, ALICE).unwrap();
        assert!(ClientSlot::take(&daemon, ALICE).is_none());
        let _third = ClientSlot::take(&daemon, BOB).unwrap();
        assert!(ClientSlot::take(&daemon, 1002).is_none());
        assert!(ClientSlot::take(&daemon, 0).is_some(), "root is never locked out");
        drop(first);
        assert!(ClientSlot::take(&daemon, 1002).is_some());
    }

    #[tokio::test]
    async fn chord_changes_are_published_once() {
        let daemon = daemon(&FakeSessions::default(), Limits::default());
        let mut changes = daemon.chord.subscribe();
        ask(&daemon, DAEMON, &IpcRequest::GetSnapshot).await;
        assert!(!changes.has_changed().unwrap());
        ask(&daemon, DAEMON, &IpcRequest::SetChord { chord: ChordId::Low }).await;
        assert_eq!(changes.borrow_and_update().active, ChordId::Low);
    }
}
