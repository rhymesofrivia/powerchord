//! power-profiles-daemon compatible D-Bus service.
//!
//! Serves `org.freedesktop.UPower.PowerProfiles` and the older `net.hadess.PowerProfiles`.
//! Both are thin views of one [`Bridge`], so holds and profile changes are always shared.
//! Changes require the same authorization as the Unix socket, based on the sender's UID.

use std::collections::{HashMap, HashSet};
use std::future::poll_fn;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use powerchord_core::{ChordId, HardwareBackend};
use tokio::sync::Mutex;
use tokio::task::JoinSet;
use tokio::time::{Instant, MissedTickBehavior};
use tracing::{info, warn};
use zbus::export::futures_core::Stream;
use zbus::fdo::{self, RequestNameFlags};
use zbus::message::{Header, Type as MessageType};
use zbus::names::BusName;
use zbus::object_server::SignalEmitter;
use zbus::zvariant::{OwnedValue, Value};
use zbus::{interface, Connection, MatchRule, MessageStream};

use crate::holds::{Hold, HoldError, HoldTable, BALANCED, PERFORMANCE, POWER_SAVER};
use crate::server::Daemon;

const UPOWER: &str = "org.freedesktop.UPower.PowerProfiles";
const UPOWER_PATH: &str = "/org/freedesktop/UPower/PowerProfiles";
const HADESS: &str = "net.hadess.PowerProfiles";
const HADESS_PATH: &str = "/net/hadess/PowerProfiles";
const DBUS: &str = "org.freedesktop.DBus";

/// How often the users behind active holds are checked again.
const RECHECK_INTERVAL: Duration = Duration::from_secs(10);
/// Consecutive failed lookups after which a user's holds end anyway. A restart of logind must not
/// end them, but nobody may keep them for good by outliving it: this allows 20 to 30 seconds.
const MAX_FAILED_CHECKS: u32 = 3;

type Dict = HashMap<String, OwnedValue>;

fn chord_to_ppd_name(chord: ChordId) -> &'static str {
    match chord {
        ChordId::Low => POWER_SAVER,
        ChordId::Medium => BALANCED,
        ChordId::Max | ChordId::MaxLlm => PERFORMANCE,
    }
}

fn ppd_name_to_chord(name: &str) -> Option<ChordId> {
    match name {
        POWER_SAVER => Some(ChordId::Low),
        BALANCED => Some(ChordId::Medium),
        PERFORMANCE => Some(ChordId::Max),
        _ => None,
    }
}

fn dict<const N: usize>(entries: [(&str, &str); N]) -> Dict {
    entries
        .into_iter()
        .map(|(key, value)| {
            let value = Value::from(value).try_to_owned().expect("strings hold no descriptors");
            (key.to_string(), value)
        })
        .collect()
}

fn failed(err: impl std::fmt::Display) -> fdo::Error {
    fdo::Error::Failed(err.to_string())
}

#[derive(Default)]
struct Holds {
    table: HoldTable,
    /// Chord that was active before the first hold.
    base: Option<ChordId>,
    /// Failed authorization checks by user since the last successful one.
    failed_checks: HashMap<u32, u32>,
}

impl Holds {
    /// Drops holds that a manual profile change has already ended in the backend.
    fn take_cancelled(&mut self, backend: &dyn HardwareBackend) -> Vec<Hold> {
        if backend.chord_hold_active() {
            Vec::new()
        } else {
            self.table.take_all()
        }
    }

    fn apply(&mut self, backend: &mut dyn HardwareBackend) -> fdo::Result<()> {
        let target = match self.table.effective() {
            None => {
                self.base = None;
                None
            }
            Some(profile) => {
                let base = *self.base.get_or_insert_with(|| backend.snapshot().active_chord);
                // Several chords can satisfy one profile. Prefer the one the user picked.
                if chord_to_ppd_name(base) == profile {
                    Some(base)
                } else {
                    ppd_name_to_chord(profile)
                }
            }
        };
        backend.set_chord_hold(target).map_err(failed)
    }
}

/// Values last announced with `PropertiesChanged`.
struct Published {
    profile: &'static str,
    holds: Vec<Hold>,
}

/// State behind both interfaces. Lock order: `published`, `holds`, then the backend.
/// No D-Bus call is awaited while `holds` or the backend is locked.
struct Bridge {
    daemon: Arc<Daemon>,
    holds: Mutex<Holds>,
    published: Mutex<Published>,
}

impl Bridge {
    async fn active_profile(&self) -> String {
        let chord = self.daemon.chord.borrow().active;
        chord_to_ppd_name(chord).to_string()
    }

    /// Returns the sender's UID.
    async fn authorize(&self, connection: &Connection, sender: &str) -> fdo::Result<u32> {
        let reply = connection
            .call_method(Some(DBUS), "/org/freedesktop/DBus", Some(DBUS), "GetConnectionUnixUser", &sender)
            .await;
        let uid: Option<u32> = reply.ok().and_then(|reply| reply.body().deserialize().ok());
        match uid {
            Some(uid) if self.daemon.auth.is_authorized(uid).await => {
                // Every new hold passes here, so failures from before an earlier one ended do not
                // count against it either.
                self.holds.lock().await.failed_checks.remove(&uid);
                Ok(uid)
            }
            _ => Err(fdo::Error::AccessDenied(
                "güç profilini değiştirmek için etkin bir yerel oturum gerekir".to_string(),
            )),
        }
    }

    async fn select(&self, connection: &Connection, sender: &str, profile: &str) -> fdo::Result<()> {
        let chord = ppd_name_to_chord(profile)
            .ok_or_else(|| fdo::Error::InvalidArgs(format!("unknown power profile: {profile:?}")))?;
        self.authorize(connection, sender).await?;
        {
            let mut backend = self.daemon.backend.lock().await;
            let result = backend.set_chord(chord);
            // The chord also changes when a control behind it fails.
            self.daemon.publish(backend.as_ref());
            result.map_err(failed)?;
        }
        info!(profile, %chord, "D-Bus ActiveProfile changed");
        self.announce(connection).await;
        Ok(())
    }

    async fn hold(
        &self,
        connection: &Connection,
        sender: &str,
        (profile, reason, application_id): (String, String, String),
        interface: &'static str,
    ) -> fdo::Result<u32> {
        let uid = self.authorize(connection, sender).await?;
        let (cookie, cancelled) = {
            let mut holds = self.holds.lock().await;
            let mut backend = self.daemon.backend.lock().await;
            let cancelled = holds.take_cancelled(backend.as_ref());
            if holds.table.holds().is_empty() {
                holds.base = None;
            }
            let added = holds
                .table
                .add(&profile, reason, application_id, (sender.to_string(), uid), interface);
            let result = match added {
                Ok(cookie) => match holds.apply(backend.as_mut()) {
                    Ok(()) => Ok(cookie),
                    Err(err) => {
                        // The caller gets no cookie, so nobody could ever end this hold. The
                        // backend switched even if a control behind the chord failed.
                        let _ = holds.table.release(cookie, sender);
                        self.reapply(&mut holds, backend.as_mut());
                        Err(err)
                    }
                },
                Err(err) => Err(hold_error(err)),
            };
            self.daemon.publish(backend.as_ref());
            (result, cancelled)
        };
        self.notify_released(connection, &cancelled).await;
        self.announce(connection).await;
        let cookie = cookie?;
        // The client may have left before the hold was recorded, in which case its
        // NameOwnerChanged signal has already been handled.
        let alive = connection
            .call_method(Some(DBUS), "/org/freedesktop/DBus", Some(DBUS), "NameHasOwner", &sender)
            .await
            .ok()
            .and_then(|reply| reply.body().deserialize::<bool>().ok());
        if alive != Some(true) {
            self.client_left(connection, sender).await;
        }
        Ok(cookie)
    }

    async fn release(&self, connection: &Connection, sender: &str, cookie: u32) -> fdo::Result<()> {
        let hold = {
            let mut holds = self.holds.lock().await;
            let mut backend = self.daemon.backend.lock().await;
            let hold = holds.table.release(cookie, sender).map_err(hold_error)?;
            self.reapply(&mut holds, backend.as_mut());
            hold
        };
        self.notify_released(connection, &[hold]).await;
        self.announce(connection).await;
        Ok(())
    }

    async fn client_left(&self, connection: &Connection, owner: &str) {
        {
            let mut holds = self.holds.lock().await;
            if !holds.table.drop_owner(owner) {
                return;
            }
            let mut backend = self.daemon.backend.lock().await;
            self.reapply(&mut holds, backend.as_mut());
        }
        self.announce(connection).await;
    }

    /// Ends the holds of users who are no longer allowed to place them, for example because their
    /// session is no longer in front. Nothing is locked while the sessions are looked up.
    async fn recheck_holders(&self, connection: &Connection) {
        let checked = self.holds.lock().await.table.holds().to_vec();
        if checked.is_empty() {
            return;
        }
        let mut lookups = JoinSet::new();
        for uid in checked.iter().map(|hold| hold.uid).collect::<HashSet<_>>() {
            let daemon = Arc::clone(&self.daemon);
            lookups.spawn(async move { (uid, daemon.auth.check(uid).await) });
        }
        let answers = lookups.join_all().await;

        let ended = {
            let mut holds = self.holds.lock().await;
            let mut denied = HashSet::new();
            let mut failed_checks = HashMap::new();
            for (uid, answer) in answers {
                match answer {
                    Ok(true) => {}
                    Ok(false) => {
                        denied.insert(uid);
                    }
                    Err(_) => {
                        let failures = holds.failed_checks.get(&uid).unwrap_or(&0) + 1;
                        if failures >= MAX_FAILED_CHECKS {
                            denied.insert(uid);
                        } else {
                            failed_checks.insert(uid, failures);
                        }
                    }
                }
            }
            holds.failed_checks = failed_checks;
            // Only what existed before the lookup. Newer holds were authorized just now.
            let cookies: Vec<u32> = checked
                .iter()
                .filter(|hold| denied.contains(&hold.uid))
                .map(|hold| hold.cookie)
                .collect();
            let ended = holds.table.revoke(&cookies);
            if ended.is_empty() {
                return;
            }
            let mut backend = self.daemon.backend.lock().await;
            self.reapply(&mut holds, backend.as_mut());
            ended
        };
        info!(count = ended.len(), "holds ended because their users may no longer change settings");
        self.notify_released(connection, &ended).await;
        self.announce(connection).await;
    }

    /// The bus went away and took every holder with it.
    async fn all_clients_left(&self) {
        let mut holds = self.holds.lock().await;
        holds.table.take_all();
        let mut backend = self.daemon.backend.lock().await;
        self.reapply(&mut holds, backend.as_mut());
    }

    fn reapply(&self, holds: &mut Holds, backend: &mut dyn HardwareBackend) {
        // Without an active override the user has already chosen something else.
        if backend.chord_hold_active() {
            if let Err(err) = holds.apply(backend) {
                warn!("önceki güç profiline dönülemedi: {err}");
            }
        }
        self.daemon.publish(backend);
    }

    /// Follows changes made elsewhere: CLI, GUI and automation.
    async fn chord_changed(&self, connection: &Connection) {
        let cancelled = {
            let mut holds = self.holds.lock().await;
            let backend = self.daemon.backend.lock().await;
            holds.take_cancelled(backend.as_ref())
        };
        self.notify_released(connection, &cancelled).await;
        self.announce(connection).await;
    }

    /// Tells each holder, on the interface it used, that its hold is over.
    async fn notify_released(&self, connection: &Connection, holds: &[Hold]) {
        for hold in holds {
            let upower = hold.interface == UPOWER;
            let path = if upower { UPOWER_PATH } else { HADESS_PATH };
            let (Ok(emitter), Ok(owner)) =
                (SignalEmitter::new(connection, path), BusName::try_from(hold.owner.as_str()))
            else {
                continue;
            };
            let emitter = emitter.set_destination(owner);
            let _ = if upower {
                UpowerInterface::profile_released(&emitter, hold.cookie).await
            } else {
                HadessInterface::profile_released(&emitter, hold.cookie).await
            };
        }
    }

    /// Emits `PropertiesChanged` on both interfaces for whatever differs from the last time.
    async fn announce(&self, connection: &Connection) {
        let mut published = self.published.lock().await;
        let holds = self.holds.lock().await.table.holds().to_vec();
        let profile = chord_to_ppd_name(self.daemon.chord.borrow().active);
        let mut changed: HashMap<&str, Value<'_>> = HashMap::new();
        if published.profile != profile {
            changed.insert("ActiveProfile", Value::from(profile));
        }
        if published.holds != holds {
            changed.insert("ActiveProfileHolds", Value::from(describe(&holds)));
        }
        if changed.is_empty() {
            return;
        }
        for (path, interface) in [(UPOWER_PATH, UPOWER), (HADESS_PATH, HADESS)] {
            let body = (interface, &changed, Vec::<&str>::new());
            let sent = connection
                .emit_signal(None::<&str>, path, "org.freedesktop.DBus.Properties", "PropertiesChanged", &body)
                .await;
            if let Err(err) = sent {
                warn!("PropertiesChanged gönderilemedi: {err}");
            }
        }
        *published = Published { profile, holds };
    }
}

fn hold_error(err: HoldError) -> fdo::Error {
    match err {
        HoldError::InvalidProfile => {
            fdo::Error::InvalidArgs("only power-saver and performance can be held".to_string())
        }
        HoldError::TextTooLong => fdo::Error::InvalidArgs("reason or application id is too long".to_string()),
        HoldError::TooMany => fdo::Error::LimitsExceeded("too many profile holds".to_string()),
        HoldError::NotFound => fdo::Error::InvalidArgs("no hold with this cookie".to_string()),
        HoldError::NotOwner => {
            fdo::Error::AccessDenied("the hold belongs to another client".to_string())
        }
    }
}

fn describe(holds: &[Hold]) -> Vec<Dict> {
    holds
        .iter()
        .map(|hold| {
            dict([
                ("Profile", hold.profile),
                ("Reason", &hold.reason),
                ("ApplicationId", &hold.application_id),
            ])
        })
        .collect()
}

fn sender<'h>(header: &'h Header<'_>) -> fdo::Result<&'h str> {
    header
        .sender()
        .map(|name| name.as_str())
        .ok_or_else(|| fdo::Error::AccessDenied("message has no sender".to_string()))
}

/// The two names differ only in their interface name, which must be a literal for `interface`.
macro_rules! power_profiles_interface {
    ($type:ident, $name:literal) => {
        struct $type(Arc<Bridge>);

        #[interface(name = $name)]
        impl $type {
            // `Bridge::announce` reports every change, on both interfaces. The generated setter
            // repeats it on its own. zbus can only suppress that by claiming in the introspection
            // data that there are no signals, which clients may rely on. A repeat is harmless.
            #[zbus(property)]
            async fn active_profile(&self) -> String {
                self.0.active_profile().await
            }

            #[zbus(property)]
            async fn set_active_profile(
                &self,
                profile: String,
                #[zbus(connection)] connection: &Connection,
                #[zbus(header)] header: Option<Header<'_>>,
            ) -> fdo::Result<()> {
                let header = header
                    .ok_or_else(|| fdo::Error::AccessDenied("message has no header".to_string()))?;
                self.0.select(connection, sender(&header)?, &profile).await
            }

            #[zbus(property)]
            async fn profiles(&self) -> Vec<Dict> {
                [POWER_SAVER, BALANCED, PERFORMANCE]
                    .map(|name| dict([("Profile", name), ("Driver", "powerchord")]))
                    .to_vec()
            }

            /// No optional power-profiles-daemon actions are implemented.
            #[zbus(property)]
            async fn actions(&self) -> Vec<String> {
                Vec::new()
            }

            #[zbus(property)]
            async fn performance_degraded(&self) -> String {
                String::new()
            }

            #[zbus(property)]
            async fn active_profile_holds(&self) -> Vec<Dict> {
                describe(self.0.holds.lock().await.table.holds())
            }

            async fn hold_profile(
                &self,
                profile: String,
                reason: String,
                application_id: String,
                #[zbus(connection)] connection: &Connection,
                #[zbus(header)] header: Header<'_>,
            ) -> fdo::Result<u32> {
                let request = (profile, reason, application_id);
                self.0.hold(connection, sender(&header)?, request, $name).await
            }

            async fn release_profile(
                &self,
                cookie: u32,
                #[zbus(connection)] connection: &Connection,
                #[zbus(header)] header: Header<'_>,
            ) -> fdo::Result<()> {
                self.0.release(connection, sender(&header)?, cookie).await
            }

            #[zbus(signal)]
            async fn profile_released(emitter: &SignalEmitter<'_>, cookie: u32) -> zbus::Result<()>;
        }
    };
}

power_profiles_interface!(UpowerInterface, "org.freedesktop.UPower.PowerProfiles");
power_profiles_interface!(HadessInterface, "net.hadess.PowerProfiles");

async fn next_message(stream: &mut MessageStream) -> Option<zbus::Result<zbus::Message>> {
    poll_fn(|context| Pin::new(&mut *stream).poll_next(context)).await
}

/// Releases the holds of clients that disconnect from the bus.
async fn watch_clients(bridge: Arc<Bridge>, connection: Connection, mut stream: MessageStream) {
    while let Some(message) = next_message(&mut stream).await {
        let Ok(message) = message else { continue };
        let body = message.body();
        if let Ok((name, _old, new)) = body.deserialize::<(&str, &str, &str)>() {
            if new.is_empty() && name.starts_with(':') {
                bridge.client_left(&connection, name).await;
            }
        }
    }
    warn!("D-Bus bağlantısı kapandı; profil tutmaları bırakıldı");
    bridge.all_clients_left().await;
}

async fn watch_chord(bridge: Arc<Bridge>, connection: Connection) {
    let mut changes = bridge.daemon.chord.subscribe();
    // Covers a change between creating the bridge and subscribing.
    bridge.chord_changed(&connection).await;
    while changes.changed().await.is_ok() {
        bridge.chord_changed(&connection).await;
    }
}

async fn watch_holders(bridge: Arc<Bridge>, connection: Connection) {
    // There are no holds yet, so the first check can wait.
    let mut interval = tokio::time::interval_at(Instant::now() + RECHECK_INTERVAL, RECHECK_INTERVAL);
    interval.set_missed_tick_behavior(MissedTickBehavior::Delay);
    loop {
        interval.tick().await;
        bridge.recheck_holders(&connection).await;
    }
}

/// Serves both names on an established connection. Fails when either name is taken.
async fn serve(daemon: Arc<Daemon>, connection: &Connection) -> zbus::Result<Arc<Bridge>> {
    let profile = chord_to_ppd_name(daemon.chord.borrow().active);
    let bridge = Arc::new(Bridge {
        daemon,
        holds: Mutex::default(),
        published: Mutex::new(Published { profile, holds: Vec::new() }),
    });
    let server = connection.object_server();
    server.at(UPOWER_PATH, UpowerInterface(Arc::clone(&bridge))).await?;
    server.at(HADESS_PATH, HadessInterface(Arc::clone(&bridge))).await?;
    // Subscribe before the names exist, so that no holder can vanish unnoticed.
    let rule = MatchRule::builder()
        .msg_type(MessageType::Signal)
        .sender(DBUS)?
        .interface(DBUS)?
        .member("NameOwnerChanged")?
        .build();
    let clients = MessageStream::for_match_rule(rule, connection, None).await?;
    for name in [UPOWER, HADESS] {
        // Neither take a name from a running service nor let one take ours.
        connection.request_name_with_flags(name, RequestNameFlags::DoNotQueue.into()).await?;
    }
    tokio::spawn(watch_clients(Arc::clone(&bridge), connection.clone(), clients));
    tokio::spawn(watch_chord(Arc::clone(&bridge), connection.clone()));
    tokio::spawn(watch_holders(Arc::clone(&bridge), connection.clone()));
    Ok(bridge)
}

/// Starts the bridge. Never fails the daemon: without a bus, or when another service such as
/// power-profiles-daemon owns a name, only the Unix socket is served.
pub async fn start_dbus_bridge(daemon: Arc<Daemon>, use_session_bus: bool) -> Option<Connection> {
    let bus = if use_session_bus { "session" } else { "system" };
    let connection = if use_session_bus {
        Connection::session().await
    } else {
        Connection::system().await
    };
    let started = match connection {
        Ok(connection) => serve(daemon, &connection).await.map(|_| connection),
        Err(err) => Err(err),
    };
    match started {
        Ok(connection) => {
            info!(bus, "UPower.PowerProfiles D-Bus bridge active");
            Some(connection)
        }
        Err(zbus::Error::NameTaken) => {
            warn!("başka bir güç profili servisi çalıştığı için D-Bus köprüsü pasif başlatıldı");
            None
        }
        Err(err) => {
            warn!("D-Bus köprüsü pasif başlatıldı: {err}");
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::testing::FakeSessions;
    use crate::auth::Authorizer;
    use crate::server::Limits;
    use crate::test_bus::TestBus;
    use std::sync::atomic::Ordering;

    use powerchord_core::{LinuxStandardBackend, MockNitro16Backend, MockWorkload};
    use zbus::Proxy;

    struct Fixture {
        bus: TestBus,
        daemon: Arc<Daemon>,
        bridge: Arc<Bridge>,
        connection: Connection,
        signals: MessageStream,
    }

    fn own_uid() -> u32 {
        unsafe { libc::getuid() }
    }

    impl Fixture {
        /// `daemon_uid` differs from the test's own UID to exercise the session policy.
        async fn new(sessions: FakeSessions, daemon_uid: u32) -> Self {
            Self::with(Box::new(MockNitro16Backend::in_memory()), sessions, daemon_uid).await
        }

        async fn with(
            backend: Box<dyn HardwareBackend>,
            sessions: FakeSessions,
            daemon_uid: u32,
        ) -> Self {
            let bus = TestBus::start();
            let auth = Authorizer::new(daemon_uid, Box::new(sessions));
            let daemon = Daemon::new(backend, auth, Limits::default());
            let connection = bus.connect().await;
            let monitor = bus.connect().await;
            let rule = MatchRule::builder()
                .msg_type(MessageType::Signal)
                .member("PropertiesChanged")
                .unwrap()
                .build();
            let signals = MessageStream::for_match_rule(rule, &monitor, None).await.unwrap();
            let bridge = serve(Arc::clone(&daemon), &connection).await.unwrap();
            Self { bus, daemon, bridge, connection, signals }
        }

        async fn authorized() -> Self {
            Self::new(FakeSessions::default(), own_uid()).await
        }

        async fn client(&self) -> Client {
            Client(self.bus.connect().await)
        }

        async fn chord(&self) -> ChordId {
            self.daemon.backend.lock().await.snapshot().active_chord
        }

        /// Changes the chord the way the CLI or GUI does.
        async fn set_chord(&self, chord: ChordId) {
            let mut backend = self.daemon.backend.lock().await;
            backend.set_chord(chord).unwrap();
            self.daemon.publish(backend.as_ref());
        }

        /// Next announced value of `property` on `interface`.
        async fn announced(&mut self, interface: &str, property: &str) -> OwnedValue {
            loop {
                let message = next_message(&mut self.signals).await.unwrap().unwrap();
                let body = message.body();
                let (name, mut changed, _): (String, Dict, Vec<String>) =
                    body.deserialize().unwrap();
                if name == interface {
                    if let Some(value) = changed.remove(property) {
                        return value;
                    }
                }
            }
        }
    }

    struct Client(Connection);

    impl Client {
        async fn proxy(&self, interface: &'static str) -> Proxy<'static> {
            let path = if interface == UPOWER { UPOWER_PATH } else { HADESS_PATH };
            zbus::proxy::Builder::new(&self.0)
                .destination(interface)
                .unwrap()
                .path(path)
                .unwrap()
                .interface(interface)
                .unwrap()
                .cache_properties(zbus::proxy::CacheProperties::No)
                .build()
                .await
                .unwrap()
        }

        async fn hold_on(&self, interface: &'static str, profile: &str) -> zbus::Result<u32> {
            self.proxy(interface).await.call("HoldProfile", &(profile, "test", "app")).await
        }

        async fn hold(&self, profile: &str) -> zbus::Result<u32> {
            self.hold_on(UPOWER, profile).await
        }

        async fn release(&self, cookie: u32) -> zbus::Result<()> {
            self.proxy(UPOWER).await.call("ReleaseProfile", &cookie).await
        }

        async fn set(&self, interface: &'static str, profile: &str) -> fdo::Result<()> {
            self.proxy(interface).await.set_property("ActiveProfile", profile).await
        }

        async fn get(&self, interface: &'static str) -> String {
            self.proxy(interface).await.get_property("ActiveProfile").await.unwrap()
        }

        async fn holds(&self, interface: &'static str) -> usize {
            let proxy = self.proxy(interface).await;
            proxy.get_property::<Vec<Dict>>("ActiveProfileHolds").await.unwrap().len()
        }

        async fn released(&self) -> MessageStream {
            let rule = MatchRule::builder()
                .msg_type(MessageType::Signal)
                .member("ProfileReleased")
                .unwrap()
                .build();
            MessageStream::for_match_rule(rule, &self.0, None).await.unwrap()
        }
    }

    fn error_name(result: zbus::Result<impl std::fmt::Debug>) -> String {
        match result.unwrap_err() {
            zbus::Error::MethodError(name, ..) => name.to_string(),
            other => panic!("unexpected error {other}"),
        }
    }

    #[tokio::test]
    async fn changes_need_an_active_session_on_both_names() {
        let sessions = FakeSessions::default();
        let fixture = Fixture::new(sessions.clone(), own_uid() + 1).await;
        let client = fixture.client().await;
        for interface in [UPOWER, HADESS] {
            let denied = client.set(interface, POWER_SAVER).await;
            assert!(matches!(denied, Err(fdo::Error::AccessDenied(_))), "{denied:?}");
            let denied = client.hold_on(interface, POWER_SAVER).await;
            assert_eq!(error_name(denied), "org.freedesktop.DBus.Error.AccessDenied");
            assert_eq!(client.get(interface).await, BALANCED, "reading stays possible");
        }
        assert_eq!(client.holds(UPOWER).await, 0);

        sessions.active.lock().unwrap().insert(own_uid());
        client.set(UPOWER, POWER_SAVER).await.unwrap();
        assert_eq!(fixture.chord().await, ChordId::Low);
        sessions.active.lock().unwrap().clear();
        assert!(client.set(UPOWER, PERFORMANCE).await.is_err(), "same connection, session ended");
    }

    #[tokio::test]
    async fn hold_restores_the_previous_chord_and_shares_state() {
        let fixture = Fixture::authorized().await;
        let client = fixture.client().await;
        let balanced = client.hold(BALANCED).await;
        assert_eq!(error_name(balanced), "org.freedesktop.DBus.Error.InvalidArgs");

        let first = client.hold(PERFORMANCE).await.unwrap();
        let second = client.hold_on(HADESS, POWER_SAVER).await.unwrap();
        assert_eq!(fixture.chord().await, ChordId::Low, "power-saver wins");
        assert_eq!(client.holds(UPOWER).await, 2);
        assert_eq!(client.holds(HADESS).await, 2);

        let thief = fixture.client().await;
        let stolen = thief.release(first).await;
        assert_eq!(error_name(stolen), "org.freedesktop.DBus.Error.AccessDenied");

        client.release(second).await.unwrap();
        assert_eq!(fixture.chord().await, ChordId::Max);
        client.release(first).await.unwrap();
        assert_eq!(fixture.chord().await, ChordId::Medium);
        assert_eq!(
            error_name(client.release(first).await),
            "org.freedesktop.DBus.Error.InvalidArgs"
        );
    }

    #[tokio::test]
    async fn holding_performance_keeps_a_chord_that_already_qualifies() {
        let fixture = Fixture::authorized().await;
        fixture.set_chord(ChordId::MaxLlm).await;
        let client = fixture.client().await;
        let cookie = client.hold(PERFORMANCE).await.unwrap();
        assert_eq!(fixture.chord().await, ChordId::MaxLlm);
        let saver = client.hold(POWER_SAVER).await.unwrap();
        client.release(saver).await.unwrap();
        assert_eq!(fixture.chord().await, ChordId::MaxLlm);
        client.release(cookie).await.unwrap();
        assert_eq!(fixture.chord().await, ChordId::MaxLlm);
    }

    #[tokio::test]
    async fn a_failed_hold_leaves_no_override_behind() {
        let root = std::env::temp_dir().join(format!("powerchord-hold-{}", std::process::id()));
        let fan_speed = root.join("sys/devices/platform/acer-wmi/nitro_sense/fan_speed");
        std::fs::create_dir_all(fan_speed.parent().unwrap()).unwrap();
        std::fs::create_dir_all(root.join("proc")).unwrap();
        std::fs::write(&fan_speed, "0,0\n").unwrap();
        let (sys, proc_root) = (root.join("sys"), root.join("proc"));
        let backend = LinuxStandardBackend::with_roots(sys, proc_root, None, false, false);
        let before = backend.snapshot().active_chord;
        // From now on writes are accepted but never take effect.
        std::fs::remove_file(&fan_speed).unwrap();
        std::os::unix::fs::symlink("/dev/null", &fan_speed).unwrap();

        let fixture = Fixture::with(Box::new(backend), FakeSessions::default(), own_uid()).await;
        let client = fixture.client().await;
        assert!(client.hold(PERFORMANCE).await.is_err());
        assert_eq!(client.holds(UPOWER).await, 0);
        assert!(!fixture.daemon.backend.lock().await.chord_hold_active());
        assert_eq!(fixture.chord().await, before);
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[tokio::test]
    async fn disconnecting_drops_only_that_clients_holds() {
        let mut fixture = Fixture::authorized().await;
        let leaving = fixture.client().await;
        let staying = fixture.client().await;
        staying.hold(PERFORMANCE).await.unwrap();
        leaving.hold(POWER_SAVER).await.unwrap();
        for expected in [PERFORMANCE, POWER_SAVER] {
            let value = fixture.announced(UPOWER, "ActiveProfile").await;
            assert_eq!(value, OwnedValue::try_from(Value::from(expected)).unwrap());
        }
        leaving.0.close().await.unwrap();
        let value = fixture.announced(UPOWER, "ActiveProfile").await;
        assert_eq!(value, OwnedValue::try_from(Value::from(PERFORMANCE)).unwrap());
        assert_eq!(fixture.chord().await, ChordId::Max);
        assert_eq!(staying.holds(UPOWER).await, 1);
    }

    #[tokio::test]
    async fn holds_end_with_the_holders_session() {
        let sessions = FakeSessions::with(&[own_uid()]);
        let fixture = Fixture::new(sessions.clone(), own_uid() + 1).await;
        let client = fixture.client().await;
        let mut released = client.released().await;
        let recheck = || fixture.bridge.recheck_holders(&fixture.connection);

        let first = client.hold(PERFORMANCE).await.unwrap();
        let second = client.hold_on(HADESS, POWER_SAVER).await.unwrap();
        recheck().await;
        assert_eq!(client.holds(UPOWER).await, 2);

        sessions.active.lock().unwrap().clear();
        recheck().await;
        for cookie in [first, second] {
            let signal = next_message(&mut released).await.unwrap().unwrap();
            assert_eq!(signal.body().deserialize::<u32>().unwrap(), cookie);
        }
        assert_eq!(client.holds(UPOWER).await, 0);
        assert_eq!(fixture.chord().await, ChordId::Medium);
    }

    #[tokio::test]
    async fn failing_session_lookups_are_tolerated_for_a_while() {
        let sessions = FakeSessions::with(&[own_uid()]);
        let fixture = Fixture::new(sessions.clone(), own_uid() + 1).await;
        let client = fixture.client().await;
        client.hold(PERFORMANCE).await.unwrap();
        let fail = |broken| sessions.broken.store(broken, Ordering::Relaxed);
        let recheck = || fixture.bridge.recheck_holders(&fixture.connection);

        // A success in between starts the count again.
        for broken in [true, true, false, true, true] {
            fail(broken);
            recheck().await;
            assert_eq!(client.holds(UPOWER).await, 1);
        }
        fail(true);
        recheck().await;
        assert_eq!(client.holds(UPOWER).await, 0);
        assert_eq!(fixture.chord().await, ChordId::Medium);
    }

    #[tokio::test]
    async fn failed_lookups_from_before_a_successful_one_do_not_count() {
        let sessions = FakeSessions::with(&[own_uid()]);
        let fixture = Fixture::new(sessions.clone(), own_uid() + 1).await;
        let client = fixture.client().await;
        let almost_give_up = async || {
            sessions.broken.store(true, Ordering::Relaxed);
            for _ in 1..MAX_FAILED_CHECKS {
                fixture.bridge.recheck_holders(&fixture.connection).await;
                assert_eq!(client.holds(UPOWER).await, 1);
            }
            sessions.broken.store(false, Ordering::Relaxed);
        };
        for release_first in [true, false] {
            let first = client.hold(PERFORMANCE).await.unwrap();
            almost_give_up().await;
            // Placing a hold needs a successful lookup.
            let second = if release_first {
                client.release(first).await.unwrap();
                client.hold(PERFORMANCE).await.unwrap()
            } else {
                let second = client.hold(PERFORMANCE).await.unwrap();
                client.release(first).await.unwrap();
                second
            };
            almost_give_up().await;
            client.release(second).await.unwrap();
        }
    }

    #[tokio::test]
    async fn manual_change_cancels_holds_and_tells_the_holder() {
        let fixture = Fixture::authorized().await;
        let holder = fixture.client().await;
        let mut released = holder.released().await;

        let cookie = holder.hold(PERFORMANCE).await.unwrap();
        fixture.set_chord(ChordId::Low).await;
        let signal = next_message(&mut released).await.unwrap().unwrap();
        assert_eq!(signal.body().deserialize::<u32>().unwrap(), cookie);
        assert_eq!(holder.holds(UPOWER).await, 0);
        assert_eq!(fixture.chord().await, ChordId::Low);

        let cookie = holder.hold(PERFORMANCE).await.unwrap();
        let desktop = fixture.client().await;
        // Picking the held profile keeps it for good.
        desktop.set(HADESS, PERFORMANCE).await.unwrap();
        let signal = next_message(&mut released).await.unwrap().unwrap();
        assert_eq!(signal.body().deserialize::<u32>().unwrap(), cookie);
        drop(holder);
        assert_eq!(fixture.chord().await, ChordId::Max);
        assert!(!fixture.daemon.backend.lock().await.chord_hold_active());
    }

    #[tokio::test]
    async fn other_paths_emit_properties_changed_on_both_interfaces() {
        let mut fixture = Fixture::authorized().await;
        fixture.set_chord(ChordId::Low).await;
        for interface in [UPOWER, HADESS] {
            let value = fixture.announced(interface, "ActiveProfile").await;
            assert_eq!(value, OwnedValue::try_from(Value::from(POWER_SAVER)).unwrap());
        }
        {
            // Automation inside the backend, published by the ticker.
            let mut backend = fixture.daemon.backend.lock().await;
            backend.set_sim_workload(MockWorkload::Gaming).unwrap();
        }
        fixture.daemon.tick().await;
        let value = fixture.announced(HADESS, "ActiveProfile").await;
        assert_eq!(value, OwnedValue::try_from(Value::from(PERFORMANCE)).unwrap());
    }

    #[tokio::test]
    async fn every_change_is_announced_on_both_interfaces_in_order() {
        let mut fixture = Fixture::authorized().await;
        let client = fixture.client().await;
        client.set(UPOWER, POWER_SAVER).await.unwrap();
        client.set(UPOWER, POWER_SAVER).await.unwrap(); // not a change
        client.set(HADESS, PERFORMANCE).await.unwrap();
        fixture.set_chord(ChordId::Medium).await;

        let mut seen = Vec::new();
        while !seen.contains(&(HADESS.to_string(), BALANCED.to_string())) {
            let message = next_message(&mut fixture.signals).await.unwrap().unwrap();
            let body = message.body();
            let (name, changed, _): (String, Dict, Vec<String>) = body.deserialize().unwrap();
            let profile = changed["ActiveProfile"].try_clone().unwrap();
            let entry = (name, String::try_from(profile).unwrap());
            if !seen.contains(&entry) {
                seen.push(entry);
            }
        }
        let expected = [POWER_SAVER, PERFORMANCE, BALANCED]
            .map(|profile| [UPOWER, HADESS].map(|name| (name.to_string(), profile.to_string())));
        assert_eq!(seen, expected.concat());
    }

    #[tokio::test]
    async fn limits_are_enforced_over_the_bus() {
        let fixture = Fixture::authorized().await;
        let client = fixture.client().await;
        let long = "x".repeat(crate::holds::MAX_TEXT_BYTES + 1);
        let proxy = client.proxy(UPOWER).await;
        let result: zbus::Result<u32> =
            proxy.call("HoldProfile", &(PERFORMANCE, long.as_str(), "app")).await;
        assert_eq!(error_name(result), "org.freedesktop.DBus.Error.InvalidArgs");
        for _ in 0..crate::holds::MAX_HOLDS_PER_CLIENT {
            client.hold(PERFORMANCE).await.unwrap();
        }
        let extra = client.hold(PERFORMANCE).await;
        assert_eq!(error_name(extra), "org.freedesktop.DBus.Error.LimitsExceeded");
    }

    #[tokio::test]
    async fn unimplemented_actions_are_not_advertised() {
        let fixture = Fixture::authorized().await;
        let client = fixture.client().await;
        for interface in [UPOWER, HADESS] {
            let proxy = client.proxy(interface).await;
            assert!(proxy.get_property::<Vec<String>>("Actions").await.unwrap().is_empty());
        }
    }

    #[tokio::test]
    async fn losing_the_bus_ends_holds() {
        let mut fixture = Fixture::authorized().await;
        let client = fixture.client().await;
        client.hold(PERFORMANCE).await.unwrap();
        let mut changes = fixture.daemon.chord.subscribe();
        fixture.bus.stop();
        changes.changed().await.unwrap();
        assert_eq!(fixture.chord().await, ChordId::Medium);
    }

    #[tokio::test]
    async fn an_occupied_name_disables_the_bridge() {
        let fixture = Fixture::authorized().await;
        let second = fixture.bus.connect().await;
        let result = serve(Arc::clone(&fixture.daemon), &second).await.map(|_| ());
        assert!(matches!(result, Err(zbus::Error::NameTaken)), "{result:?}");
    }
}
