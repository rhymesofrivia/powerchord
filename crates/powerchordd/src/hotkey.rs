//! Hardware mode-key listener (`Acer WMI hotkeys`, `KEY_PROG4`) that cycles chords cleanly.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use powerchord_core::ChordId;
use tokio::io::unix::AsyncFd;
use tokio::io::Interest;
use tracing::{info, warn};

use crate::server::Daemon;

const TARGET_DEVICE_NAME: &str = "Acer WMI hotkeys";
const EV_KEY: u16 = 1;
const KEY_PROG4: u16 = 203;
const TIMEVAL_HEADER_SIZE: usize = std::mem::size_of::<usize>() * 2;
const INPUT_EVENT_SIZE: usize = TIMEVAL_HEADER_SIZE + 8;
const DEBOUNCE: Duration = Duration::from_millis(250);
const RETRY_DELAY: Duration = Duration::from_secs(3);

/// Mode-key cycle: `Orta -> Verimli Yüksek -> Unleashed -> Orta`.
pub fn next_mode_key_chord(current: ChordId) -> ChordId {
    match current {
        ChordId::Low => ChordId::Medium,
        ChordId::Medium => ChordId::MaxLlm,
        ChordId::MaxLlm => ChordId::Max,
        ChordId::Max => ChordId::Medium,
    }
}

/// Returns `true` when `event` is a raw Linux `input_event` key press for `KEY_PROG4`.
pub fn is_mode_key_press(event: &[u8]) -> bool {
    if event.len() != INPUT_EVENT_SIZE {
        return false;
    }
    let body = &event[TIMEVAL_HEADER_SIZE..];
    let ev_type = u16::from_ne_bytes([body[0], body[1]]);
    let code = u16::from_ne_bytes([body[2], body[3]]);
    let value = i32::from_ne_bytes([body[4], body[5], body[6], body[7]]);
    ev_type == EV_KEY && code == KEY_PROG4 && value == 1
}

fn find_hotkey_device(sysfs_input: &Path, dev_input: &Path) -> Option<PathBuf> {
    let entries = fs::read_dir(sysfs_input).ok()?;
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if !name_str.starts_with("event") {
            continue;
        }
        let Ok(dev_name) = fs::read_to_string(entry.path().join("device/name")) else {
            continue;
        };
        if dev_name.trim() == TARGET_DEVICE_NAME {
            return Some(dev_input.join(name));
        }
    }
    None
}

async fn read_device(path: &Path, daemon: &Arc<Daemon>) -> io::Result<()> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path)?;
    // SAFETY: `file` owns its raw fd exclusively for the lifetime of `async_fd`.
    let async_fd = unsafe { AsyncFd::register_with_interest(file, Interest::READABLE) }?;
    info!(device = %path.display(), "Acer mode-key listener attached");

    let mut buf = [0u8; INPUT_EVENT_SIZE];
    let mut filled = 0usize;
    let mut last_press: Option<Instant> = None;

    loop {
        let mut guard = async_fd.readable().await?;
        match guard.try_io(|inner: &AsyncFd<File>| inner.get_ref().read(&mut buf[filled..])) {
            Ok(Ok(0)) => return Ok(()),
            Ok(Ok(n)) => {
                filled += n;
                if filled == INPUT_EVENT_SIZE {
                    filled = 0;
                    if is_mode_key_press(&buf) {
                        let now = Instant::now();
                        if last_press.is_some_and(|prev| now.duration_since(prev) < DEBOUNCE) {
                            continue;
                        }
                        last_press = Some(now);
                        cycle_chord(daemon).await;
                    }
                }
            }
            Ok(Err(err)) => return Err(err),
            Err(_would_block) => continue,
        }
    }
}

async fn cycle_chord(daemon: &Arc<Daemon>) {
    let mut backend = daemon.backend.lock().await;
    let current = backend.snapshot().active_chord;
    let next = next_mode_key_chord(current);
    match backend.set_chord(next) {
        Ok(()) => {
            daemon.publish(backend.as_ref());
            info!(from = %current, to = %next, "mode key switched profile");
        }
        Err(err) => warn!(from = %current, to = %next, "mode key failed to switch profile: {err}"),
    }
}

pub async fn run_mode_key_listener(daemon: Arc<Daemon>) {
    let sysfs_input = Path::new("/sys/class/input");
    let dev_input = Path::new("/dev/input");
    loop {
        if let Some(path) = find_hotkey_device(sysfs_input, dev_input) {
            if let Err(err) = read_device(&path, &daemon).await {
                warn!(device = %path.display(), "mode-key listener stopped: {err}");
            }
        }
        tokio::time::sleep(RETRY_DELAY).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn encode_event(ev_type: u16, code: u16, value: i32) -> [u8; INPUT_EVENT_SIZE] {
        let mut buf = [0u8; INPUT_EVENT_SIZE];
        let body = &mut buf[TIMEVAL_HEADER_SIZE..];
        body[0..2].copy_from_slice(&ev_type.to_ne_bytes());
        body[2..4].copy_from_slice(&code.to_ne_bytes());
        body[4..8].copy_from_slice(&value.to_ne_bytes());
        buf
    }

    #[test]
    fn cycle_order_is_medium_max_llm_max() {
        assert_eq!(next_mode_key_chord(ChordId::Low), ChordId::Medium);
        assert_eq!(next_mode_key_chord(ChordId::Medium), ChordId::MaxLlm);
        assert_eq!(next_mode_key_chord(ChordId::MaxLlm), ChordId::Max);
        assert_eq!(next_mode_key_chord(ChordId::Max), ChordId::Medium);
    }

    #[test]
    fn parses_key_prog4_press_and_ignores_release_or_other_keys() {
        assert!(is_mode_key_press(&encode_event(EV_KEY, KEY_PROG4, 1)));
        assert!(!is_mode_key_press(&encode_event(EV_KEY, KEY_PROG4, 0)));
        assert!(!is_mode_key_press(&encode_event(EV_KEY, KEY_PROG4, 2)));
        assert!(!is_mode_key_press(&encode_event(EV_KEY, 202, 1)));
        assert!(!is_mode_key_press(&encode_event(0, KEY_PROG4, 1)));
        assert!(!is_mode_key_press(&[0u8; 4]));
    }
}
