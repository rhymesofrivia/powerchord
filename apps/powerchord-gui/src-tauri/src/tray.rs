use std::io::Cursor;
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use ksni::menu::{CheckmarkItem, StandardItem};
use ksni::{Icon, MenuItem, ToolTip};
use powerchord_core::ChordId;
use powerchord_gui_lib::{Daemon, TRAY_PROFILES};
use powerchord_ipc::session::{DisplaySessionClient, POLL_INTERVAL};
use powerchord_ipc::{IpcError, IpcRequest, IpcResponse};
use tokio::sync::{mpsc as async_mpsc, watch};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct ProfileStatus {
    active: Option<ChordId>,
    writable: bool,
}

impl ProfileStatus {
    fn from_reply(reply: &Result<IpcResponse, IpcError>) -> Self {
        match reply {
            Ok(IpcResponse::Ok { snapshot }) => Self {
                active: Some(snapshot.active_chord),
                writable: !snapshot.read_only,
            },
            _ => Self::default(),
        }
    }
}

pub(super) enum DisplayCommand {
    Refresh,
    Select(ChordId),
}

pub(super) fn spawn_display_session(
    daemon: Daemon,
    wake: mpsc::Receiver<DisplayCommand>,
    status: watch::Sender<ProfileStatus>,
) {
    thread::spawn(move || {
        let transport = daemon.clone();
        let mut client = DisplaySessionClient::for_desktop(move |request| {
            let reply = transport.exchange(request);
            if matches!(request, IpcRequest::GetSnapshot) {
                let next = ProfileStatus::from_reply(&reply);
                status.send_if_modified(|current| {
                    let changed = *current != next;
                    *current = next;
                    changed
                });
            }
            reply
        });
        loop {
            client.step();
            match wake.recv_timeout(POLL_INTERVAL) {
                Ok(DisplayCommand::Refresh) | Err(mpsc::RecvTimeoutError::Timeout) => {}
                Ok(DisplayCommand::Select(chord)) => {
                    if let Err(error) = daemon.dispatch(IpcRequest::SetChord { chord }) {
                        eprintln!("PowerChord tray profile change failed: {error:?}");
                    }
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
        }
    });
}

pub(super) struct Tray {
    pub english: bool,
    pub profile: ProfileStatus,
    pub activate: async_mpsc::Sender<String>,
    pub display: mpsc::Sender<DisplayCommand>,
    pub quit: async_mpsc::Sender<()>,
    pub icon: Icon,
}

impl Tray {
    fn show(&self) {
        let token = ksni::current_xdg_activation_token().or_else(|| {
            // Plasma can deliver the Wayland activation token just after the click.
            thread::sleep(Duration::from_millis(1));
            ksni::current_xdg_activation_token()
        });
        let _ = self.activate.try_send(token.unwrap_or_default());
    }
}

impl ksni::Tray for Tray {
    fn id(&self) -> String {
        "powerchord-tray".into()
    }

    fn title(&self) -> String {
        "PowerChord".into()
    }

    fn icon_pixmap(&self) -> Vec<Icon> {
        vec![self.icon.clone()]
    }

    fn tool_tip(&self) -> ToolTip {
        ToolTip {
            title: self.title(),
            ..Default::default()
        }
    }

    fn activate(&mut self, _: i32, _: i32) {
        self.show();
    }

    fn menu(&self) -> Vec<MenuItem<Self>> {
        let mut items = TRAY_PROFILES
            .into_iter()
            .map(|chord| {
                let label = if self.english {
                    chord.display_name_en()
                } else {
                    chord.display_name_tr()
                };
                CheckmarkItem {
                    label: label.into(),
                    checked: self.profile.active == Some(chord),
                    enabled: self.profile.writable,
                    activate: Box::new(move |tray: &mut Self| {
                        if tray.profile.writable && tray.profile.active != Some(chord) {
                            let _ = tray.display.send(DisplayCommand::Select(chord));
                        }
                    }),
                    ..Default::default()
                }
                .into()
            })
            .collect::<Vec<_>>();
        items.extend([
            MenuItem::Separator,
            StandardItem {
                label: if self.english {
                    "Show PowerChord"
                } else {
                    "PowerChord'u Göster"
                }
                .into(),
                activate: Box::new(|tray: &mut Self| tray.show()),
                ..Default::default()
            }
            .into(),
            StandardItem {
                label: if self.english { "Quit" } else { "Çıkış" }.into(),
                activate: Box::new(|tray: &mut Self| {
                    let _ = tray.quit.try_send(());
                }),
                ..Default::default()
            }
            .into(),
        ]);
        items
    }
}

pub(super) fn load_icon() -> Result<Icon, png::DecodingError> {
    let png = include_bytes!("../icons/32x32.png");
    let mut reader = png::Decoder::new(Cursor::new(png)).read_info()?;
    let info = reader.info();
    let mut pixels = vec![0; info.width as usize * info.height as usize * 4];
    let info = reader.next_frame(&mut pixels)?;
    // StatusNotifierItem expects ARGB32 in network byte order. The bundled PNG is RGBA8.
    for pixel in pixels.as_chunks_mut::<4>().0 {
        pixel.rotate_right(1);
    }
    Ok(Icon {
        width: info.width as i32,
        height: info.height as i32,
        data: pixels,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use powerchord_core::{HardwareBackend, MockNitro16Backend};

    #[test]
    fn tray_tracks_the_daemon_profile_even_when_changes_are_disabled() {
        assert_eq!(
            TRAY_PROFILES,
            [ChordId::Low, ChordId::Medium, ChordId::MaxLlm, ChordId::Max]
        );
        let mut snapshot = MockNitro16Backend::in_memory().snapshot();
        snapshot.active_chord = ChordId::MaxLlm;
        snapshot.read_only = true;
        let status = ProfileStatus::from_reply(&Ok(IpcResponse::Ok {
            snapshot: Box::new(snapshot),
        }));
        assert_eq!(status.active, Some(ChordId::MaxLlm));
        assert!(!status.writable);
        assert_eq!(
            ProfileStatus::from_reply(&Err(IpcError::EmptyResponse)),
            ProfileStatus::default()
        );
    }
}
