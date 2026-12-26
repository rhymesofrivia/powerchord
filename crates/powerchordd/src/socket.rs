//! Binding and removing the daemon's Unix socket without disturbing anything else.

use std::fs::{self, File, OpenOptions};
use std::io::{self, ErrorKind};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{FileTypeExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::thread;
use std::time::Duration;

use powerchord_core::process::effective_uid;

/// Removes its socket on drop, but only while the path still refers to the socket it created.
#[derive(Debug)]
pub struct SocketGuard {
    path: PathBuf,
    identity: (u64, u64),
}

impl Drop for SocketGuard {
    fn drop(&mut self) {
        if fs::symlink_metadata(&self.path).is_ok_and(|m| (m.dev(), m.ino()) == self.identity) {
            let _ = fs::remove_file(&self.path);
        }
    }
}

/// Binds `path`, replacing only a stale socket that belongs to the current user.
///
/// Refuses when another daemon answers on it, when it is anything but a socket (including a
/// symlink) or when someone else owns it.
pub fn bind(path: &Path, mode: u32) -> io::Result<(UnixListener, SocketGuard)> {
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    fs::create_dir_all(parent)?;
    // Two daemons starting together must not both decide that the socket is stale.
    let _starting = StartLock::acquire(path)?;
    remove_stale(path)?;
    let listener = UnixListener::bind(path)?;
    let meta = fs::symlink_metadata(path)?;
    let guard = SocketGuard {
        path: path.to_path_buf(),
        identity: (meta.dev(), meta.ino()),
    };
    fs::set_permissions(path, fs::Permissions::from_mode(mode))?;
    listener.set_nonblocking(true)?;
    Ok((listener, guard))
}

fn remove_stale(path: &Path) -> io::Result<()> {
    let refuse = |kind, reason: &str| {
        Err(io::Error::new(kind, format!("{}: {reason}", path.display())))
    };
    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(()),
        Err(err) => return Err(err),
    };
    if !meta.file_type().is_socket() {
        return refuse(ErrorKind::AlreadyExists, "soket olmayan bir dosya var, silinmedi");
    }
    if meta.uid() != effective_uid() {
        return refuse(ErrorKind::PermissionDenied, "soket başka bir kullanıcıya ait");
    }
    match UnixStream::connect(path) {
        Ok(_) => refuse(ErrorKind::AddrInUse, "başka bir powerchordd zaten çalışıyor"),
        Err(err) if err.kind() == ErrorKind::ConnectionRefused => fs::remove_file(path),
        Err(err) => Err(err),
    }
}

/// Serializes daemons that start at the same time. Held only while binding, and removed again, so it
/// does not limit other sockets.
///
/// A private file, because anyone who can open a file or directory can also lock it.
struct StartLock {
    path: PathBuf,
    _file: File,
}

impl StartLock {
    fn acquire(socket: &Path) -> io::Result<Self> {
        let mut path = socket.as_os_str().to_owned();
        path.push(".lock");
        let path = PathBuf::from(path);
        for _ in 0..20 {
            let file = open_lock_file(&path)?;
            if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
                // The previous holder may have removed the file after we opened it. Then the next
                // one creates and locks a new file.
                let ours = file.metadata()?;
                if fs::symlink_metadata(&path)
                    .is_ok_and(|m| (m.dev(), m.ino()) == (ours.dev(), ours.ino()))
                {
                    return Ok(Self { path, _file: file });
                }
                continue;
            }
            let err = io::Error::last_os_error();
            if err.kind() != ErrorKind::WouldBlock {
                return Err(err);
            }
            thread::sleep(Duration::from_millis(50));
        }
        let reason = format!("{}: başka bir powerchordd başlatılıyor", path.display());
        Err(io::Error::new(ErrorKind::WouldBlock, reason))
    }
}

impl Drop for StartLock {
    fn drop(&mut self) {
        // Still locked here; the descriptor closes afterwards.
        let _ = fs::remove_file(&self.path);
    }
}

/// Opens or creates the lock file. An existing one is accepted only if it can be nothing else than
/// a leftover of ours: the name could also have been planted to reach another file.
fn open_lock_file(path: &Path) -> io::Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .map_err(|err| io::Error::new(err.kind(), format!("{}: {err}", path.display())))?;
    let meta = file.metadata()?;
    // No links left means that the previous holder has just removed it, which the caller handles.
    if !meta.is_file() || meta.uid() != effective_uid() || meta.nlink() > 1 {
        let reason = format!("{}: kilit dosyası güvenilir değil, elle silin", path.display());
        return Err(io::Error::new(ErrorKind::PermissionDenied, reason));
    }
    if meta.mode() & 0o777 != 0o600 {
        file.set_permissions(fs::Permissions::from_mode(0o600))?;
    }
    Ok(file)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    fn temp_dir(label: &str) -> PathBuf {
        let name = format!("powerchord-sock-{label}-{}", std::process::id());
        let dir = std::env::temp_dir().join(name);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn second_instance_is_refused_and_the_first_keeps_working() {
        let dir = temp_dir("second");
        let path = dir.join("p.sock");
        let (_listener, guard) = bind(&path, 0o600).unwrap();
        assert_eq!(bind(&path, 0o600).unwrap_err().kind(), ErrorKind::AddrInUse);
        assert!(UnixStream::connect(&path).is_ok());
        assert_eq!(fs::metadata(&path).unwrap().mode() & 0o777, 0o600);
        drop(guard);
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 0, "nothing is left behind");
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn stale_socket_is_replaced() {
        let dir = temp_dir("stale");
        let path = dir.join("p.sock");
        drop(UnixListener::bind(&path).unwrap());
        assert!(path.exists());
        // Tests that spawn processes briefly duplicate the closed listener between fork and exec.
        let bound = std::iter::repeat_with(|| bind(&path, 0o666))
            .take(1000)
            .find(|result| !matches!(result, Err(err) if err.kind() == ErrorKind::AddrInUse));
        assert!(matches!(bound, Some(Ok(_))), "{bound:?}");
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn files_and_symlinks_are_never_removed() {
        let dir = temp_dir("files");
        let file = dir.join("precious");
        fs::write(&file, "data").unwrap();
        assert_eq!(bind(&file, 0o600).unwrap_err().kind(), ErrorKind::AlreadyExists);
        assert_eq!(fs::read_to_string(&file).unwrap(), "data");

        let target = dir.join("target.sock");
        drop(UnixListener::bind(&target).unwrap());
        let link = dir.join("link.sock");
        symlink(&target, &link).unwrap();
        assert!(bind(&link, 0o600).is_err());
        assert!(target.exists() && link.exists());
        fs::remove_dir_all(&dir).unwrap();
    }

    fn locked(path: &Path) -> File {
        let file = File::open(path).unwrap();
        assert_eq!(unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) }, 0);
        file
    }

    #[test]
    fn users_who_can_only_read_the_directory_cannot_block_the_daemon() {
        let dir = temp_dir("dirlock");
        let _foreign = locked(&dir);
        assert!(bind(&dir.join("p.sock"), 0o666).is_ok());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn existing_lock_files_are_checked() {
        let dir = temp_dir("lockfile");
        let path = dir.join("p.sock");
        let lock = dir.join("p.sock.lock");

        // Left behind by a crash, and too open.
        fs::write(&lock, "").unwrap();
        fs::set_permissions(&lock, fs::Permissions::from_mode(0o666)).unwrap();
        drop(bind(&path, 0o600).unwrap());
        assert!(!lock.exists());

        // Another daemon is starting.
        fs::write(&lock, "").unwrap();
        let other = locked(&lock);
        assert_eq!(bind(&path, 0o600).unwrap_err().kind(), ErrorKind::WouldBlock);
        assert!(lock.exists() && !path.exists());
        drop(other);

        // Locking, truncating or deleting must not reach other files.
        let precious = dir.join("precious");
        fs::write(&precious, "data").unwrap();
        fs::set_permissions(&precious, fs::Permissions::from_mode(0o644)).unwrap();
        fs::remove_file(&lock).unwrap();
        symlink(&precious, &lock).unwrap();
        assert!(bind(&path, 0o600).is_err());
        fs::remove_file(&lock).unwrap();
        fs::hard_link(&precious, &lock).unwrap();
        assert!(bind(&path, 0o600).is_err());
        fs::remove_file(&lock).unwrap();
        fs::create_dir(&lock).unwrap();
        assert!(bind(&path, 0o600).is_err());
        assert_eq!(fs::read_to_string(&precious).unwrap(), "data");
        assert_eq!(fs::metadata(&precious).unwrap().mode() & 0o777, 0o644);
        assert!(!path.exists());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn guard_leaves_a_successors_socket_alone() {
        let dir = temp_dir("successor");
        let path = dir.join("p.sock");
        let (_first, guard) = bind(&path, 0o600).unwrap();
        fs::rename(&path, dir.join("moved.sock")).unwrap();
        let (_second, _keep) = bind(&path, 0o600).unwrap();
        drop(guard);
        assert!(path.exists());
        fs::remove_dir_all(&dir).unwrap();
    }
}
