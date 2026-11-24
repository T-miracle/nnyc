use anyhow::{Context, Result, ensure};
use std::{
    env,
    io::{Read, Write},
    os::windows::process::CommandExt,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::mpsc,
    thread,
    time::Duration,
};
use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;

use crate::DisplayGuard;

// This pipe has no network endpoint. EOF survives abrupt termination of the owning user process.
pub(crate) struct Watchdog(Child);

impl Watchdog {
    pub fn arm(path: &Path, generation: &str) -> Result<Self> {
        let service = env::current_exe()?.with_file_name("desk-service.exe");
        let mut command = Command::new(service);
        command
            .arg("--recover-display")
            .arg(path.canonicalize()?)
            .arg(generation);
        Self::start(command)
    }

    pub(crate) fn start(mut command: Command) -> Result<Self> {
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .context("start the local display recovery process")?;
        let mut response = child
            .stdout
            .take()
            .context("watchdog handshake pipe missing")?;
        let (send, recv) = mpsc::channel();
        thread::spawn(move || {
            let mut ready = [0u8; 1];
            let _ = send.send(response.read_exact(&mut ready).is_ok() && ready == *b"R");
        });
        if recv.recv_timeout(Duration::from_secs(5)) != Ok(true) {
            let _ = child.kill();
            let _ = child.wait();
            anyhow::bail!("display recovery process did not arm");
        }
        Ok(Self(child))
    }

    pub fn alive(&mut self) -> bool {
        matches!(self.0.try_wait(), Ok(None))
    }

    pub fn disarm(mut self) {
        if let Some(mut pipe) = self.0.stdin.take() {
            let _ = pipe.write_all(b"D");
        }
        let _ = self.0.wait();
    }
}

/// The service binary enters this mode only when spawned as an ordinary console user by the host.
/// It accepts no display configuration over IPC and only recovers the journal's matching generation.
pub fn watch_display(path: PathBuf, generation: &str) -> Result<()> {
    ensure!(
        path.is_absolute() && uuid::Uuid::parse_str(generation).is_ok(),
        "invalid recovery arguments"
    );
    let mut stdout = std::io::stdout().lock();
    stdout.write_all(b"R")?;
    stdout.flush()?;
    drop(stdout);
    let mut message = [0; 1];
    if std::io::stdin().read_exact(&mut message).is_ok() && message == *b"D" {
        return Ok(());
    }
    let mut guard = DisplayGuard::new(path);
    loop {
        match guard.recover_generation(generation) {
            Ok(()) => return Ok(()),
            // A hardware or desktop transition can temporarily prevent restoration. Retain the journal.
            Err(_) => thread::sleep(Duration::from_secs(2)),
        }
    }
}
