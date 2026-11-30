//! Synchronize the ordinary user's opt-in with the installed boot service.
use crate::profile::Settings;
use anyhow::Result;
use desk_windows::host_enrollment::Enrollment;
use std::{path::{Path, PathBuf}, sync::{Mutex, mpsc}, time::Duration};

static ENROLLMENT_UPDATE: Mutex<()> = Mutex::new(());

pub fn installed() -> bool {
    std::env::current_exe().ok().and_then(|p| p.parent()?.canonicalize().ok())
        .zip(desk_windows::installed_directory().ok()).is_some_and(|(a, b)| a == b)
}

fn configure(settings: &Settings, profile: &Path) -> Result<()> {
    if settings.prelogin || !installed() { return Ok(()); }
    let enrollment = if settings.allow && !settings.secret.is_empty() && !settings.token.is_empty() {
        Some(Enrollment {
            server: settings.server.clone(), device: settings.device.clone(), secret: settings.secret.clone(),
            name: settings.name.clone(), profile: profile.canonicalize()?, privacy: settings.privacy,
            relay: settings.relay, force_software: settings.force_software, lock_on_session_end: settings.lock_on_session_end,
        })
    } else { None };
    desk_windows::console::configure_host(&profile.canonicalize()?, enrollment)
}

/// Serialize the on-disk opt-in and machine grant with the retry worker. A stale
/// startup snapshot must not re-enable a grant just removed by the user.
pub fn configure_and_save(settings: &Settings, profile: &Path) -> Result<()> {
    let _update = ENROLLMENT_UPDATE.lock().unwrap();
    configure(settings, profile)?;
    settings.save(profile)
}

/// Retry a service that is still starting, without blocking the media or input loop.
pub struct Synchronizer(mpsc::Sender<()>);
impl Drop for Synchronizer { fn drop(&mut self) { let _ = self.0.send(()); } }
pub fn watch(profile: PathBuf) -> Option<Synchronizer> {
    if !installed() { return None; }
    let (stop, shutdown) = mpsc::channel();
    std::thread::Builder::new().name("host-enrollment-sync".into()).spawn(move || {
        loop {
            {
                let _update = ENROLLMENT_UPDATE.lock().unwrap();
                if let Ok(settings) = Settings::load(&profile) { let _ = configure(&settings, &profile); }
            }
            if !matches!(shutdown.recv_timeout(Duration::from_secs(5)), Err(mpsc::RecvTimeoutError::Timeout)) { break; }
        }
    }).ok()?;
    Some(Synchronizer(stop))
}
