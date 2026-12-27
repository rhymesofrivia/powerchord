use std::future::pending;
use std::io;
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::process::{ExitStatus, Stdio};
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::UnixStream as AsyncUnixStream;
use tokio::process::{Child, Command};
use tokio::time::timeout;

pub(super) struct WindowProcess {
    child: Child,
    control: Option<AsyncUnixStream>,
    pending_show: Option<String>,
}

pub(super) enum WindowEvent {
    Refresh,
    Closed(io::Result<ExitStatus>),
}

impl WindowProcess {
    fn spawn(dev_mock: bool, token: &str) -> io::Result<Self> {
        let (control, window) = UnixStream::pair()?;
        control.set_nonblocking(true)?;
        let control = AsyncUnixStream::from_std(control)?;
        let executable = std::env::current_exe()?.with_file_name("powerchord-gui-window");
        let mut command = Command::new(executable);
        command
            .stdin(Stdio::from(OwnedFd::from(window)))
            .kill_on_drop(true)
            .env_remove("XDG_ACTIVATION_TOKEN")
            .env_remove("DESKTOP_STARTUP_ID");
        if !token.is_empty() {
            command.env("DESKTOP_STARTUP_ID", token);
        }
        if dev_mock {
            command.arg("--dev-mock");
        }
        Ok(Self {
            child: command.spawn()?,
            control: Some(control),
            pending_show: None,
        })
    }

    pub async fn show(window: &mut Option<Self>, dev_mock: bool, token: &str) -> io::Result<()> {
        if let Some(current) = window.as_mut() {
            if current.child.try_wait()?.is_none() {
                if current.pending_show.is_some() {
                    return Ok(());
                }
                if current.send_show(token).await.is_ok() {
                    current.pending_show = Some(token.to_owned());
                    return Ok(());
                }
            }
            if let Some(old) = window.take() {
                old.stop().await;
            }
        }
        *window = Some(Self::spawn(dev_mock, token)?);
        Ok(())
    }

    async fn send_show(&mut self, token: &str) -> io::Result<()> {
        let mut message = serde_json::to_vec(token)?;
        message.push(b'\n');
        let control = self.control.as_mut().ok_or(io::ErrorKind::BrokenPipe)?;
        timeout(Duration::from_millis(250), control.write_all(&message)).await?
    }

    pub async fn event(window: &mut Option<Self>) -> WindowEvent {
        let Some(window) = window.as_mut() else {
            return pending().await;
        };
        let mut message = [0];
        loop {
            if let Some(control) = window.control.as_mut() {
                tokio::select! {
                    // Read any final acknowledgement before interpreting process exit.
                    biased;
                    result = control.read(&mut message) => {
                        match (result, message[0]) {
                            (Ok(1), b'a') => window.pending_show = None,
                            (Ok(1), b'r') => return WindowEvent::Refresh,
                            (Ok(0) | Err(_), _) => window.control = None,
                            _ => {}
                        }
                    }
                    status = window.child.wait() => return WindowEvent::Closed(status),
                }
            } else {
                return WindowEvent::Closed(window.child.wait().await);
            }
        }
    }

    // Retry only an activation forwarded to a window which closed before presenting.
    // A fresh child has no pending activation, so startup failure cannot loop.
    pub fn unhandled_show(self) -> Option<String> {
        self.pending_show
    }

    pub async fn stop(mut self) {
        // Closing the tray side tells the child to exit, also when the tray is killed.
        drop(self.control.take());
        if timeout(Duration::from_secs(2), self.child.wait())
            .await
            .is_err()
        {
            let _ = self.child.kill().await;
        }
    }
}
