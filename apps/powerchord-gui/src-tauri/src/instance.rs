//! One production GUI per desktop session bus. Duplicate launches only request window activation.

use std::time::Duration;
use tokio::sync::mpsc::Sender;

use zbus::{connection::Builder, Connection};

const BUS_NAME: &str = "co.syndice.powerchord.Desktop";
const DEV_BUS_NAME: &str = "co.syndice.powerchord.DeveloperDesktop";
const OBJECT_PATH: &str = "/co/syndice/powerchord/Desktop";
const INTERFACE: &str = "co.syndice.powerchord.Desktop";

struct Activation(Sender<String>);

#[zbus::interface(name = "co.syndice.powerchord.Desktop")]
impl Activation {
    fn show(&self) {
        // Coalesce requests while GTK starts or is already opening the window.
        let _ = self.0.try_send(String::new());
    }

    fn show_with_token(&self, token: String) {
        let _ = self.0.try_send(token);
    }
}

/// Hold the name until the GUI exits. An autostart launch leaves an existing window alone.
pub(super) async fn register(
    activation: Sender<String>,
    minimized: bool,
    dev_mock: bool,
    startup_token: &str,
) -> zbus::Result<Option<Connection>> {
    let name = if dev_mock { DEV_BUS_NAME } else { BUS_NAME };
    register_on(Builder::session, name, activation, minimized, startup_token).await
}

fn is_owner_gone(error: &zbus::Error) -> bool {
    matches!(
        error,
        zbus::Error::MethodError(name, ..)
            if matches!(
                name.as_str(),
                "org.freedesktop.DBus.Error.ServiceUnknown"
                    | "org.freedesktop.DBus.Error.NameHasNoOwner"
                    | "org.freedesktop.DBus.Error.UnknownObject"
            )
    )
}

async fn register_on<'a>(
    bus: impl Fn() -> zbus::Result<Builder<'a>>,
    name: &str,
    activation: Sender<String>,
    minimized: bool,
    startup_token: &str,
) -> zbus::Result<Option<Connection>> {
    for attempt in 0..3 {
        match bus()?
            .serve_at(OBJECT_PATH, Activation(activation.clone()))?
            .name(name)?
            .replace_existing_names(false)
            .allow_name_replacements(false)
            .build()
            .await
        {
            Ok(connection) => return Ok(Some(connection)),
            Err(zbus::Error::NameTaken) => {
                if minimized {
                    return Ok(None);
                }
                let connection = bus()?
                    .method_timeout(Duration::from_secs(2))
                    .build()
                    .await?;
                let mut legacy_show = startup_token.is_empty();
                let mut result = Ok(());
                if !legacy_show {
                    result = connection
                        .call_method(
                            Some(name),
                            OBJECT_PATH,
                            Some(INTERFACE),
                            "ShowWithToken",
                            &(startup_token,),
                        )
                        .await
                        .map(|_| ());
                    // A launcher can be newer than the tray still running after an upgrade.
                    legacy_show = matches!(&result, Err(zbus::Error::MethodError(name, ..))
                        if name.as_str() == "org.freedesktop.DBus.Error.UnknownMethod");
                }
                if legacy_show {
                    result = connection
                        .call_method(Some(name), OBJECT_PATH, Some(INTERFACE), "Show", &())
                        .await
                        .map(|_| ());
                }
                match result {
                    Ok(_) => return Ok(None),
                    Err(error) if is_owner_gone(&error) && attempt < 2 => continue,
                    Err(error) => return Err(error),
                }
            }
            Err(error) => return Err(error),
        }
    }
    unreachable!("all attempts return or retry")
}

#[cfg(test)]
mod tests {
    use std::io::{BufRead, BufReader};
    use std::process::{Child, Command, Stdio};
    use tokio::sync::mpsc;

    use super::*;

    struct PrivateBus(Child);

    impl Drop for PrivateBus {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    #[test]
    fn recognizes_errors_when_previous_owner_disappears() {
        let dummy_msg = || {
            zbus::Message::method_call("/", "Show")
                .unwrap()
                .build(&())
                .unwrap()
        };
        for name in [
            "org.freedesktop.DBus.Error.ServiceUnknown",
            "org.freedesktop.DBus.Error.NameHasNoOwner",
            "org.freedesktop.DBus.Error.UnknownObject",
        ] {
            let err = zbus::Error::MethodError(
                zbus::names::OwnedErrorName::try_from(name).unwrap(),
                None,
                dummy_msg(),
            );
            assert!(is_owner_gone(&err), "{name}");
        }
        let denied = zbus::Error::MethodError(
            zbus::names::OwnedErrorName::try_from("org.freedesktop.DBus.Error.AccessDenied")
                .unwrap(),
            None,
            dummy_msg(),
        );
        assert!(!is_owner_gone(&denied));
        assert!(!is_owner_gone(&zbus::Error::NameTaken));
    }

    #[tokio::test]
    async fn duplicate_launch_activates_the_owner_without_claiming_the_name() {
        let mut bus = PrivateBus(
            Command::new("dbus-daemon")
                .args(["--session", "--nofork", "--print-address=1"])
                .stdout(Stdio::piped())
                .spawn()
                .unwrap(),
        );
        let mut address = String::new();
        BufReader::new(bus.0.stdout.take().unwrap())
            .read_line(&mut address)
            .unwrap();
        let builder = || Builder::address(address.trim());
        let (activate, mut receiver) = mpsc::channel(1);
        let owner = register_on(builder, BUS_NAME, activate.clone(), true, "")
            .await
            .unwrap()
            .unwrap();
        assert!(register_on(builder, BUS_NAME, activate.clone(), true, "")
            .await
            .unwrap()
            .is_none());
        assert!(receiver.try_recv().is_err(), "autostart must remain hidden");
        assert!(register_on(builder, BUS_NAME, activate.clone(), false, "")
            .await
            .unwrap()
            .is_none());
        assert!(
            receiver.try_recv().is_ok(),
            "normal launch activates the owner"
        );
        assert!(register_on(
            builder,
            BUS_NAME,
            activate.clone(),
            false,
            "activation-token"
        )
        .await
        .unwrap()
        .is_none());
        assert_eq!(receiver.try_recv().unwrap(), "activation-token");
        assert!(
            register_on(builder, DEV_BUS_NAME, activate.clone(), false, "")
                .await
                .unwrap()
                .is_some()
        );
        owner.close().await.unwrap();
        let next_owner = register_on(builder, BUS_NAME, activate, false, "")
            .await
            .unwrap();
        assert!(
            next_owner.is_some(),
            "new launch claims the name once the previous owner closes"
        );
    }
}
