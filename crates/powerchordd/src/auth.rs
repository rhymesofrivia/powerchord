//! Who may change laptop state through the daemon.
//!
//! Policy, evaluated for every request because sessions change while connections stay open:
//!
//! 1. root and the user running the daemon are always allowed;
//! 2. any other user needs an active local session: logind (or elogind) must report a session
//!    of class `user` that is active, attached to a seat and not remote;
//! 3. on systems without logind or elogind, membership in the `powerchord` group is required.
//!    The group is not created automatically, so the default there is to deny. It never counts
//!    where logind or elogind is installed, even if that service is not working.
//!
//! A failed or slow lookup denies. Everyone else gets a reduced read-only snapshot.

use std::collections::HashMap;
use std::fs;
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use powerchord_ipc::IpcRequest;
use tokio::sync::Mutex;
use tokio::time::timeout;
use tracing::{info, warn};
use zbus::zvariant::{OwnedObjectPath, OwnedValue, Value};

/// Any of these means that logind is responsible: systemd is running, the service has run since
/// boot, or systemd-logind or elogind is installed. Testing files instead of the bus name keeps a
/// crashed, stopped or never started logind from being mistaken for a system without one.
const LOGIND_MARKERS: [&str; 3] = [
    "/run/systemd/system",
    "/run/systemd/seats",
    "/usr/share/dbus-1/system-services/org.freedesktop.login1.service",
];
const LOGIND: &str = "org.freedesktop.login1";
/// Errors that say that a session does not exist. Any other error says nothing about it.
const SESSION_GONE: [&str; 2] =
    ["org.freedesktop.DBus.Error.UnknownObject", "org.freedesktop.login1.NoSuchSession"];
const OPT_IN_GROUP: &str = "powerchord";
/// Must stay below the 2 s read timeout of existing clients.
const LOOKUP_TIMEOUT: Duration = Duration::from_millis(1500);

/// What a peer needs in order to have a request carried out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Access {
    /// Anyone; the answer is reduced for unauthorized peers.
    Read,
    /// An authorized user as defined by the module policy.
    Control,
    /// An authorized user, limited to processes they own unless root.
    OwnProcess,
}

/// Deliberately has no wildcard arm: a new request does not compile until it is classified.
/// Anything that changes or reports state on behalf of a session is `Control`.
pub fn required_access(request: &IpcRequest) -> Access {
    match request {
        IpcRequest::GetSnapshot => Access::Read,

        // Hardware and policy.
        IpcRequest::SetChord { .. }
        | IpcRequest::SetFanMode { .. }
        | IpcRequest::SetDgpuTgpLimit { .. }
        | IpcRequest::UpdateChordProfile { .. }
        | IpcRequest::SetFanCurves { .. }
        | IpcRequest::SetBatteryChargeLimit80 { .. }
        | IpcRequest::SetAutomation { .. }
        | IpcRequest::SetKeyboard { .. }
        | IpcRequest::SetUsbOffCharging { .. }
        | IpcRequest::SetLcdOverdrive { .. }
        | IpcRequest::SetBootSound { .. }
        | IpcRequest::ResetGpuClocks => Access::Control,

        // Changes no hardware, but everybody sees it as the state of the panel.
        IpcRequest::ReportDisplay { .. } => Access::Control,

        // Interface preference, but stored in the shared system configuration.
        IpcRequest::SetTheme { .. } => Access::Control,

        // Simulator only; other backends reject these.
        IpcRequest::SetSimHdmi { .. }
        | IpcRequest::SetSimDiscordHog { .. }
        | IpcRequest::SetSimAcPower { .. }
        | IpcRequest::SetSimWorkload { .. } => Access::Control,

        IpcRequest::ReleaseDgpuProcess { .. } => Access::OwnProcess,
    }
}

pub type Lookup<'a> = Pin<Box<dyn Future<Output = Result<bool, String>> + Send + 'a>>;

/// Answers whether a user is currently entitled to control the machine.
pub trait SessionSource: Send + Sync {
    fn may_control(&self, uid: u32) -> Lookup<'_>;
}

pub struct Authorizer {
    daemon_uid: u32,
    sessions: Box<dyn SessionSource>,
    lookup_failing: AtomicBool,
}

impl Authorizer {
    pub fn new(daemon_uid: u32, sessions: Box<dyn SessionSource>) -> Self {
        Self {
            daemon_uid,
            sessions,
            lookup_failing: AtomicBool::new(false),
        }
    }

    pub async fn is_authorized(&self, uid: u32) -> bool {
        self.check(uid).await.unwrap_or(false)
    }

    /// Tells a definite "no" apart from a failed or slow lookup. Decide about new requests with
    /// [`Self::is_authorized`] instead.
    pub async fn check(&self, uid: u32) -> Result<bool, String> {
        if uid == 0 || uid == self.daemon_uid {
            return Ok(true);
        }
        let result = timeout(LOOKUP_TIMEOUT, self.sessions.may_control(uid))
            .await
            .unwrap_or_else(|_| Err("oturum sorgusu zaman aşımına uğradı".to_string()));
        // Log transitions only: any local user can trigger lookups at will.
        let was_failing = self.lookup_failing.swap(result.is_err(), Ordering::Relaxed);
        match &result {
            Err(err) if !was_failing => {
                warn!("oturum doğrulanamadı, istekler reddediliyor: {err}");
            }
            Ok(_) if was_failing => info!("oturum doğrulaması yeniden çalışıyor"),
            _ => {}
        }
        result
    }
}

/// Production session source: logind or elogind, else the opt-in group.
pub struct SystemSessions {
    /// Logind is responsible when any of these exists.
    markers: Vec<PathBuf>,
    accounts: PathBuf,
    /// `None` selects the system bus.
    bus_address: Option<String>,
    connection: Mutex<Option<zbus::Connection>>,
}

impl SystemSessions {
    pub fn new() -> Self {
        Self::with(LOGIND_MARKERS.map(PathBuf::from).into(), PathBuf::from("/etc"), None)
    }

    fn with(markers: Vec<PathBuf>, accounts: PathBuf, bus_address: Option<String>) -> Self {
        Self {
            markers,
            accounts,
            bus_address,
            connection: Mutex::new(None),
        }
    }

    async fn connection(&self) -> zbus::Result<zbus::Connection> {
        let mut cached = self.connection.lock().await;
        if let Some(connection) = &*cached {
            return Ok(connection.clone());
        }
        let builder = match &self.bus_address {
            Some(address) => zbus::connection::Builder::address(address.as_str())?,
            None => zbus::connection::Builder::system()?,
        };
        let connection = builder.build().await?;
        *cached = Some(connection.clone());
        Ok(connection)
    }

    async fn ask_logind(&self, uid: u32) -> zbus::Result<bool> {
        let connection = self.connection().await?;
        let reply = connection
            .call_method(
                Some(LOGIND),
                "/org/freedesktop/login1",
                Some("org.freedesktop.login1.Manager"),
                "ListSessions",
                &(),
            )
            .await?;
        type Session = (String, u32, String, String, OwnedObjectPath);
        let sessions: Vec<Session> = reply.body().deserialize()?;
        for (_, _, _, _, path) in sessions.into_iter().filter(|session| session.1 == uid) {
            let reply = connection
                .call_method(
                    Some(LOGIND),
                    &path,
                    Some("org.freedesktop.DBus.Properties"),
                    "GetAll",
                    &"org.freedesktop.login1.Session",
                )
                .await;
            match reply {
                Ok(reply) => {
                    let properties: HashMap<String, OwnedValue> = reply.body().deserialize()?;
                    if is_active_local_session(&properties) {
                        return Ok(true);
                    }
                }
                // The session ended after it was listed.
                Err(zbus::Error::MethodError(name, ..)) if SESSION_GONE.contains(&name.as_str()) => {}
                Err(err) => return Err(err),
            }
        }
        Ok(false)
    }

    fn group_grants(&self, uid: u32) -> Result<bool, String> {
        let read = |name: &str| {
            fs::read_to_string(self.accounts.join(name)).map_err(|err| format!("{name}: {err}"))
        };
        Ok(is_group_member(&read("passwd")?, &read("group")?, uid))
    }
}

impl SessionSource for SystemSessions {
    fn may_control(&self, uid: u32) -> Lookup<'_> {
        Box::pin(async move {
            let mut has_logind = false;
            for marker in &self.markers {
                has_logind |= marker.try_exists().map_err(|err| err.to_string())?;
            }
            if !has_logind {
                return self.group_grants(uid);
            }
            let answer = self.ask_logind(uid).await;
            if answer.is_err() {
                *self.connection.lock().await = None;
            }
            answer.map_err(|err| err.to_string())
        })
    }
}

/// Greeters, lock screens, cron jobs and SSH logins do not qualify.
fn is_active_local_session(properties: &HashMap<String, OwnedValue>) -> bool {
    let flag = |name: &str| match properties.get(name).map(|value| &**value) {
        Some(Value::Bool(value)) => Some(*value),
        _ => None,
    };
    let class = match properties.get("Class").map(|value| &**value) {
        Some(Value::Str(class)) => class.as_str(),
        _ => return false,
    };
    // `Seat` is a (name, object path) pair with an empty name when there is no seat.
    let has_seat = match properties.get("Seat").map(|value| &**value) {
        Some(Value::Structure(seat)) => {
            matches!(seat.fields().first(), Some(Value::Str(name)) if !name.is_empty())
        }
        _ => false,
    };
    flag("Active") == Some(true)
        && flag("Remote") == Some(false)
        && has_seat
        && (class == "user" || class.starts_with("user-"))
}

/// Reads local accounts only. Network accounts need an explicit entry in `/etc/group`.
fn is_group_member(passwd: &str, group: &str, uid: u32) -> bool {
    let Some(group) = group
        .lines()
        .map(|line| line.split(':').collect::<Vec<_>>())
        .find(|fields| fields.len() == 4 && fields[0] == OPT_IN_GROUP)
    else {
        return false;
    };
    passwd
        .lines()
        .map(|line| line.split(':').collect::<Vec<_>>())
        .filter(|fields| fields.len() == 7 && fields[2].parse() == Ok(uid))
        .any(|user| user[3] == group[2] || group[3].split(',').any(|name| name == user[0]))
}

#[cfg(test)]
pub mod testing {
    use super::*;
    use std::collections::HashSet;
    use std::sync::{Arc, Mutex as StdMutex};

    /// Mutable set of users with an active local session.
    #[derive(Clone, Default)]
    pub struct FakeSessions {
        pub active: Arc<StdMutex<HashSet<u32>>>,
        pub broken: Arc<AtomicBool>,
    }

    impl FakeSessions {
        pub fn with(uids: &[u32]) -> Self {
            let fake = Self::default();
            fake.active.lock().unwrap().extend(uids);
            fake
        }
    }

    impl SessionSource for FakeSessions {
        fn may_control(&self, uid: u32) -> Lookup<'_> {
            let answer = if self.broken.load(Ordering::Relaxed) {
                Err("fake failure".to_string())
            } else {
                Ok(self.active.lock().unwrap().contains(&uid))
            };
            Box::pin(std::future::ready(answer))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::testing::FakeSessions;
    use super::*;
    use crate::test_bus::TestBus;
    use zbus::interface;
    use zbus::zvariant::ObjectPath;

    #[tokio::test]
    async fn root_and_owner_never_depend_on_the_lookup() {
        let sessions = FakeSessions::with(&[1000]);
        let auth = Authorizer::new(500, Box::new(sessions.clone()));
        assert!(auth.is_authorized(1000).await);
        assert!(!auth.is_authorized(1001).await, "a UID above 1000 alone is not enough");

        sessions.broken.store(true, Ordering::Relaxed);
        assert!(auth.is_authorized(0).await);
        assert!(auth.is_authorized(500).await);
        assert!(!auth.is_authorized(1000).await, "lookup failures deny");
    }

    #[tokio::test]
    async fn sessions_are_checked_again_for_every_request() {
        let sessions = FakeSessions::with(&[1000]);
        let auth = Authorizer::new(0, Box::new(sessions.clone()));
        assert!(auth.is_authorized(1000).await);
        *sessions.active.lock().unwrap() = [1001].into();
        assert!(!auth.is_authorized(1000).await);
        assert!(auth.is_authorized(1001).await);
    }

    #[tokio::test]
    async fn hanging_lookup_is_denied() {
        struct Hanging;
        impl SessionSource for Hanging {
            fn may_control(&self, _uid: u32) -> Lookup<'_> {
                Box::pin(std::future::pending())
            }
        }
        assert!(!Authorizer::new(0, Box::new(Hanging)).is_authorized(1000).await);
    }

    #[test]
    fn group_opt_in() {
        let passwd = "root:x:0:0::/root:/bin/sh\nalice:x:1000:1000::/home/a:/bin/sh\n\
                      bob:x:1001:970::/home/b:/bin/sh\ncarol:x:1002:1002::/home/c:/bin/sh\n";
        let group = "wheel:x:998:carol\npowerchord:x:970:alice,dave\n";
        assert!(is_group_member(passwd, group, 1000));
        assert!(is_group_member(passwd, group, 1001), "primary group counts");
        assert!(!is_group_member(passwd, group, 1002));
        assert!(!is_group_member(passwd, group, 1003), "unknown user");
        assert!(!is_group_member(passwd, "wheel:x:998:alice\n", 1000), "no group, no access");
    }

    /// One session object of the fake logind.
    struct FakeSession {
        active: bool,
        remote: bool,
        seat: &'static str,
        class: &'static str,
    }

    #[interface(name = "org.freedesktop.login1.Session")]
    impl FakeSession {
        #[zbus(property)]
        fn active(&self) -> bool {
            self.active
        }
        #[zbus(property)]
        fn remote(&self) -> bool {
            self.remote
        }
        #[zbus(property)]
        fn seat(&self) -> (String, OwnedObjectPath) {
            (self.seat.to_string(), ObjectPath::from_static_str("/").unwrap().into())
        }
        #[zbus(property)]
        fn class(&self) -> String {
            self.class.to_string()
        }
    }

    struct FakeManager(Vec<u32>);

    fn session_path(index: usize) -> OwnedObjectPath {
        ObjectPath::try_from(format!("/org/freedesktop/login1/session/{index}")).unwrap().into()
    }

    #[interface(name = "org.freedesktop.login1.Manager")]
    impl FakeManager {
        fn list_sessions(&self) -> Vec<(String, u32, String, String, OwnedObjectPath)> {
            let row = |(i, uid): (usize, &u32)| {
                (i.to_string(), *uid, String::new(), String::new(), session_path(i))
            };
            self.0.iter().enumerate().map(row).collect()
        }
    }

    #[tokio::test]
    async fn logind_sessions_decide() {
        let bus = TestBus::start();
        let session = |uid, active, remote, seat, class| {
            (uid, FakeSession { active, remote, seat, class })
        };
        let sessions = vec![
            session(1000, false, false, "seat0", "user"),
            session(1000, true, false, "seat0", "user"),
            session(1001, false, false, "seat0", "user"), // switched away
            session(1002, true, true, "", "user"),        // SSH
            session(1003, true, false, "", "user"),       // no seat, for example cron
            session(1004, true, false, "seat0", "greeter"),
            session(1005, true, false, "seat0", "user-early"),
        ];
        let mut uids: Vec<u32> = sessions.iter().map(|(uid, _)| *uid).collect();
        uids.push(1006); // listed, but the object is already gone
        uids.push(1007); // answers with another error
        let failing = session_path(uids.len() - 1);
        let connection = bus.connect().await;
        let server = connection.object_server();
        server.at("/org/freedesktop/login1", FakeManager(uids)).await.unwrap();
        for (index, (_, session)) in sessions.into_iter().enumerate() {
            server.at(session_path(index), session).await.unwrap();
        }
        server.at(failing, FakeManager(Vec::new())).await.unwrap();
        connection.request_name(LOGIND).await.unwrap();

        let source = SystemSessions::with(vec!["/".into()], "/nonexistent".into(), Some(bus.address()));
        let mut allowed = Vec::new();
        assert!(source.may_control(1007).await.is_err(), "says nothing about the session");
        for uid in [1000, 1001, 1002, 1003, 1004, 1005, 1006, 1008] {
            if source.may_control(uid).await.unwrap() {
                allowed.push(uid);
            }
        }
        assert_eq!(allowed, [1000, 1005]);

        connection.release_name(LOGIND).await.unwrap();
        assert!(source.may_control(1000).await.is_err(), "logind crashed");
        connection.request_name(LOGIND).await.unwrap();
        assert!(source.may_control(1000).await.unwrap(), "recovers without a restart");
    }

    #[tokio::test]
    async fn the_group_counts_only_where_logind_does_not_exist() {
        let dir = std::env::temp_dir().join(format!("powerchord-group-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("passwd"), "alice:x:1000:1000::/home/a:/bin/sh\n").unwrap();
        fs::write(dir.join("group"), "powerchord:x:970:alice\n").unwrap();
        let source = |markers: &[&str], address: &str| {
            let markers = markers.iter().map(|name| dir.join(name)).collect();
            SystemSessions::with(markers, dir.clone(), Some(address.to_string()))
        };
        let no_bus = "unix:path=/nonexistent/bus";
        let markers = ["system", "seats", "login1.service"];
        assert_eq!(source(&markers, no_bus).may_control(1000).await, Ok(true));
        assert_eq!(source(&markers, no_bus).may_control(1001).await, Ok(false));

        // The bus works, but nobody provides logind on it.
        let bus = TestBus::start();
        for marker in markers {
            fs::write(dir.join(marker), "").unwrap();
            for address in [no_bus, &bus.address()] {
                let answer = source(&markers, address).may_control(1000).await;
                assert!(answer.is_err(), "{marker}, {address}: {answer:?}");
            }
            fs::remove_file(dir.join(marker)).unwrap();
        }
        fs::remove_dir_all(&dir).unwrap();
    }
}
