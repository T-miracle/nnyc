use std::{
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    path::{Path, PathBuf},
    ptr,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use windows_sys::Win32::{
    UI::{Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
};

use crate::{
    Mode,
    display::change_mode,
    interactive_desktop,
    session::lock_confirmed,
    topology::{Config, Snapshot, target_name},
};

const MAX_GRACE: Duration = Duration::from_secs(15);
const JOURNAL_LIMIT: u64 = 1024 * 1024;

#[derive(Serialize, Deserialize)]
struct Journal {
    version: u8,
    generation: String,
    topology: Option<Snapshot>,
    private_target: Option<String>,
}

/// Register the escape shortcut on its own Windows message queue. Hold it while physical screens are hidden.
struct Hotkey {
    stop: mpsc::Sender<()>,
    triggered: Arc<AtomicBool>,
    worker: Option<thread::JoinHandle<()>>,
}

impl Hotkey {
    fn register() -> Result<Self> {
        let (ready_tx, ready_rx) = mpsc::sync_channel(1);
        let (stop, stopped) = mpsc::channel();
        let triggered = Arc::new(AtomicBool::new(false));
        let signal = triggered.clone();
        let worker = thread::Builder::new()
            .name("desk-local-recovery".into())
            .spawn(move || unsafe {
                let ok = RegisterHotKey(
                    ptr::null_mut(),
                    1,
                    MOD_ALT | MOD_CONTROL | MOD_SHIFT | MOD_NOREPEAT,
                    u32::from(VK_F10),
                );
                if ok == 0 {
                    let _ = ready_tx.send(Err(std::io::Error::last_os_error()));
                    return;
                }
                let _ = ready_tx.send(Ok(()));
                let mut msg = MSG::default();
                while matches!(
                    stopped.recv_timeout(Duration::from_millis(30)),
                    Err(mpsc::RecvTimeoutError::Timeout)
                ) {
                    while PeekMessageW(&mut msg, ptr::null_mut(), WM_HOTKEY, WM_HOTKEY, PM_REMOVE)
                        != 0
                    {
                        if msg.wParam == 1 {
                            signal.store(true, Ordering::Release);
                        }
                    }
                }
                UnregisterHotKey(ptr::null_mut(), 1);
            })?;
        ready_rx
            .recv()?
            .context("cannot reserve local Ctrl+Alt+Shift+F10 recovery shortcut")?;
        Ok(Self {
            stop,
            triggered,
            worker: Some(worker),
        })
    }
}

impl Drop for Hotkey {
    fn drop(&mut self) {
        let _ = self.stop.send(());
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

/// Durable display changes belong to a single host process. Call tick at startup and every 250 ms,
/// including while there is no network peer. All methods must be serialized by the session owner.
pub struct DisplayGuard {
    path: PathBuf,
    lease: Option<File>,
    saved: Option<Journal>,
    deadline: Option<Instant>,
    /// A pending teardown retains its lock policy across display-restore retries.
    pending_lock: Option<bool>,
    recovery_notice: Option<String>,
    emergency: bool,
    hotkey: Option<Hotkey>,
    watchdog: Option<crate::watchdog::Watchdog>,
}

impl DisplayGuard {
    pub fn new(journal: PathBuf) -> Self {
        Self {
            path: journal,
            lease: None,
            saved: None,
            deadline: None,
            pending_lock: None,
            recovery_notice: None,
            emergency: false,
            hotkey: None,
            watchdog: None,
        }
    }

    fn parent(&self) -> Result<&Path> {
        self.path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .context("journal needs a directory")
    }

    fn lease(&mut self) -> Result<()> {
        if self.lease.is_none() {
            fs::create_dir_all(self.parent()?)?;
            let lease_file = OpenOptions::new()
                .create(true)
                .truncate(false)
                .read(true)
                .write(true)
                .open(self.path.with_extension("recovery.lock"))?;
            lease_file
                .try_lock()
                .context("another host process owns this recovery journal")?;
            self.lease = Some(lease_file);
        }
        Ok(())
    }

    fn recover_orphan(&mut self) -> Result<()> {
        if self.saved.is_some() || !self.path.try_exists()? {
            return Ok(());
        }
        self.lease()?;
        if !self.path.try_exists()? {
            return Ok(());
        }
        let mut bytes = Vec::new();
        File::open(&self.path)?
            .take(JOURNAL_LIMIT + 1)
            .read_to_end(&mut bytes)?;
        ensure!(
            bytes.len() as u64 <= JOURNAL_LIMIT,
            "oversized recovery journal"
        );
        let journal: Journal =
            serde_json::from_slice(&bytes).context("cannot read desktop recovery journal")?;
        ensure!(journal.version == 1, "unknown recovery journal version");
        self.saved = Some(journal);
        self.pending_lock = Some(true);
        Ok(())
    }

    pub(crate) fn recover_generation(&mut self, expected: &str) -> Result<()> {
        self.recover_orphan()?;
        if self
            .saved
            .as_ref()
            .is_some_and(|j| j.generation == expected)
        {
            self.finish(true)?;
        }
        Ok(())
    }

    fn persist(&self) -> Result<()> {
        let mut tmp = tempfile::NamedTempFile::new_in(self.parent()?)?;
        serde_json::to_writer(
            &mut tmp,
            &self.saved.as_ref().context("no session journal")?,
        )?;
        tmp.flush()?;
        tmp.as_file().sync_all()?;
        tmp.persist(&self.path)?;
        Ok(())
    }

    /// Arm orphan recovery before accepting a controller, even if it never changes a display mode.
    pub fn begin_session(&mut self) -> Result<()> {
        self.begin_with(crate::watchdog::Watchdog::arm)
    }

    fn begin_with(
        &mut self,
        launch: impl FnOnce(&Path, &str) -> Result<crate::watchdog::Watchdog>,
    ) -> Result<()> {
        self.record_session()?;
        if let Some(watchdog) = self.watchdog.as_mut() {
            if watchdog.alive() {
                return Ok(());
            }
            self.emergency = true;
            self.pending_lock = Some(true);
            bail!("session recovery process exited");
        }
        match launch(&self.path, &self.saved.as_ref().unwrap().generation) {
            Ok(watchdog) => {
                self.watchdog = Some(watchdog);
                Ok(())
            }
            Err(error) => {
                // A session never reaches the caller until the ordinary-user watcher acknowledges.
                fs::remove_file(&self.path).context("cannot discard unarmed session journal")?;
                self.saved = None;
                self.lease = None;
                Err(error)
            }
        }
    }

    fn record_session(&mut self) -> Result<()> {
        self.lease()?;
        self.recover_orphan()?;
        ensure!(
            self.pending_lock.is_none(),
            "previous session recovery is pending"
        );
        if self.saved.is_none() {
            self.saved = Some(Journal {
                version: 1,
                generation: uuid::Uuid::new_v4().to_string(),
                topology: None,
                private_target: None,
            });
            if let Err(error) = self.persist() {
                self.saved = None;
                return Err(error);
            }
        }
        Ok(())
    }

    fn snapshot(&mut self) -> Result<()> {
        self.begin_session()?;
        if self.saved.as_ref().is_some_and(|j| j.topology.is_none()) {
            let original = Snapshot::capture(&Config::active()?)?;
            self.saved.as_mut().unwrap().topology = Some(original);
            if let Err(error) = self.persist() {
                self.saved.as_mut().unwrap().topology = None;
                return Err(error);
            }
        }
        Ok(())
    }

    pub fn set_mode(&mut self, id: &str, mode: Mode) -> Result<()> {
        ensure!(interactive_desktop(), "desktop is protected");
        if self.privacy_active() {
            self.verify_privacy()?;
        }
        self.snapshot()?;
        change_mode(id, mode)?;
        if self.privacy_active() {
            self.verify_privacy()?;
        }
        Ok(())
    }

    pub fn privacy(&mut self, id: &str) -> Result<()> {
        ensure!(crate::desktop_state() == crate::DesktopState::Interactive || crate::desktop_state().native_console(),
            "privacy requires the owner's active physical console");
        ensure!(!self.privacy_active(), "privacy is already active");
        let active = Config::active()?;
        let desired = Snapshot::capture(&active)?.private_route(id)?;
        let selected = active
            .paths
            .iter()
            .find(|p| target_name(p).is_ok_and(|(name, _)| name == desired.0[0].target_path))
            .context("virtual adapter disappeared")?;
        crate::driver::verified_signer(selected.targetInfo.adapterId)?;
        let shortcut = Hotkey::register()?;
        self.snapshot()?;
        self.saved.as_mut().unwrap().private_target = Some(desired.0[0].target_path.clone());
        // Commit intent before the first call that could remove a physical display.
        if let Err(error) = self.persist() {
            self.saved.as_mut().unwrap().private_target = None;
            return Err(error);
        }
        self.hotkey = Some(shortcut);
        if let Err(error) = desired.restore().and_then(|_| self.verify_privacy()) {
            self.pending_lock = Some(true);
            self.emergency = true;
            return Err(error.context("privacy activation failed; lock and recovery pending"));
        }
        Ok(())
    }

    /// Explicitly reveal the saved screens while the authorized controller remains connected.
    /// Automatic teardown and orphan recovery exclusively use the confirmed-lock path.
    pub fn disable_privacy(&mut self) -> Result<()> {
        ensure!(interactive_desktop(), "desktop is protected");
        self.verify_privacy()?;
        self.disable_with(Snapshot::restore)
    }

    fn disable_with(&mut self, restore: impl FnOnce(&Snapshot) -> Result<()>) -> Result<()> {
        ensure!(
            self.pending_lock.is_none() && self.deadline.is_none(),
            "session is disconnected or closing"
        );
        let journal = self.saved.as_ref().context("no live session")?;
        ensure!(journal.private_target.is_some(), "privacy is inactive");
        let original = journal
            .topology
            .as_ref()
            .context("missing recovery topology")?;
        if let Err(error) = restore(original) {
            self.emergency = true;
            self.pending_lock = Some(true);
            return Err(error.context("display reveal failed; recovery pending"));
        }
        let private_target = self.saved.as_mut().unwrap().private_target.take();
        if let Err(error) = self.persist() {
            self.saved.as_mut().unwrap().private_target = private_target;
            self.emergency = true;
            self.pending_lock = Some(true);
            return Err(error.context("cannot commit display reveal; recovery pending"));
        }
        self.hotkey = None;
        Ok(())
    }

    fn disarm_session_helpers(&mut self) {
        self.hotkey = None;
        if let Some(watchdog) = self.watchdog.take() {
            watchdog.disarm();
        }
    }

    pub fn privacy_active(&self) -> bool {
        self.saved
            .as_ref()
            .is_some_and(|s| s.private_target.is_some())
    }

    pub fn take_recovery_notice(&mut self) -> Option<String> {
        self.recovery_notice.take()
    }

    pub fn recovery_pending(&self) -> bool {
        self.pending_lock.is_some()
    }

    /// Check actual target identity and physical-path count, including mirrored targets.
    pub fn verify_privacy(&self) -> Result<()> {
        ensure!(self.pending_lock.is_none(), "session is closing");
        let expected = self
            .saved
            .as_ref()
            .and_then(|s| s.private_target.as_ref())
            .context("privacy is inactive")?;
        let active = Config::active()?;
        let [path] = active.paths.as_slice() else {
            bail!("privacy requires precisely one active target");
        };
        ensure!(
            crate::topology::virtual_output(path)
                && target_name(path)?.0.eq_ignore_ascii_case(expected),
            "selected virtual output is no longer isolated"
        );
        Ok(())
    }

    pub fn disconnected(&mut self, grace: Duration) {
        self.deadline
            .get_or_insert_with(|| Instant::now() + grace.min(MAX_GRACE));
    }

    pub fn reconnected(&mut self) {
        if self
            .deadline
            .take()
            .is_some_and(|deadline| Instant::now() >= deadline)
        {
            self.pending_lock = Some(true);
        }
    }

    pub fn take_emergency(&mut self) -> bool {
        std::mem::take(&mut self.emergency)
    }

    pub fn tick(&mut self) -> Result<()> {
        self.recover_orphan()?;
        if self.pending_lock.is_none() && self.saved.is_some() {
            let watcher_lost = self.watchdog.as_mut().is_none_or(|w| !w.alive());
            let privacy_failed = self.privacy_active()
                && (self
                    .hotkey
                    .as_ref()
                    .is_some_and(|h| h.triggered.swap(false, Ordering::AcqRel))
                    || self.verify_privacy().is_err());
            if watcher_lost || privacy_failed {
                self.emergency = true;
                self.pending_lock = Some(true);
            }
        }
        if self.deadline.is_some_and(|d| Instant::now() >= d) {
            self.pending_lock = Some(true);
        }
        if let Some(lock) = self.pending_lock {
            self.finish(lock)?;
        }
        Ok(())
    }

    /// A normal close follows the host preference. Privacy and crash recovery
    /// confirm the Windows lock before revealing any physical output.
    pub fn finish(&mut self, lock_requested: bool) -> Result<()> {
        self.finish_with(lock_requested, lock_confirmed, Snapshot::recover)
    }

    fn finish_with(
        &mut self,
        lock_requested: bool,
        lock: impl FnOnce() -> Result<()>,
        restore: impl FnOnce(&Snapshot, bool) -> Result<Option<String>>,
    ) -> Result<()> {
        self.recover_orphan()?;
        if self.saved.is_none() {
            self.pending_lock = None;
            self.deadline = None;
            return Ok(());
        }
        let require_lock = lock_requested
            || self.privacy_active()
            || self.pending_lock == Some(true)
            || self.deadline.is_some_and(|until| Instant::now() >= until);
        self.pending_lock = Some(require_lock);
        self.deadline = None;
        if require_lock {
            lock()?;
        }
        self.apply_saved(require_lock, restore)
    }

    /// Restore temporary modes. Restoring a private session always goes through the lock interlock.
    pub fn restore(&mut self) -> Result<()> {
        self.recover_orphan()?;
        if self.pending_lock.is_some() || self.privacy_active() {
            return self.finish(self.pending_lock.unwrap_or(true));
        }
        if let Some(j) = self.saved.as_mut()
            && let Some(s) = j.topology.as_ref()
        {
            s.restore()?;
            j.topology = None;
            self.persist()?;
        }
        Ok(())
    }

    fn apply_saved(
        &mut self,
        require_lock: bool,
        restore: impl FnOnce(&Snapshot, bool) -> Result<Option<String>>,
    ) -> Result<()> {
        if let Some(original) = self.saved.as_ref().and_then(|j| j.topology.as_ref())
            && let Some(note) = restore(original, require_lock)?
        {
            let generation = &self.saved.as_ref().unwrap().generation;
            let archive = self
                .path
                .with_extension(format!("degraded-{generation}.json"));
            let mut tmp = tempfile::NamedTempFile::new_in(self.parent()?)?;
            serde_json::to_writer_pretty(
                &mut tmp,
                &serde_json::json!({"notice":note,"original":self.saved}),
            )?;
            tmp.flush()?;
            tmp.as_file().sync_all()?;
            tmp.persist(&archive)?;
            self.recovery_notice = Some(format!("{note} 原拓扑已保存至 {}", archive.display()));
        }
        if self.saved.is_some() && self.path.try_exists()? {
            fs::remove_file(&self.path)?;
        }
        self.saved = None;
        self.pending_lock = None;
        self.deadline = None;
        self.disarm_session_helpers();
        self.lease = None;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn closing_an_ordinary_session_restores_its_mode_without_locking() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("display.json");
        let mut guard = DisplayGuard::new(path.clone());
        guard.record_session()?;
        guard.saved.as_mut().unwrap().topology = Some(Snapshot(vec![]));
        guard.finish_with(
            false,
            || panic!("closing a normal desktop must leave Windows unlocked by default"),
            |_, locked| {
                assert!(!locked);
                Ok(None)
            },
        )?;
        assert!(!path.exists() && !guard.recovery_pending());
        Ok(())
    }

    #[test]
    fn private_and_orphaned_sessions_lock_even_when_the_exit_setting_is_off() -> Result<()> {
        for orphaned in [false, true] {
            let dir = tempfile::tempdir()?;
            let path = dir.path().join("display.json");
            let mut guard = DisplayGuard::new(path.clone());
            guard.record_session()?;
            guard.saved.as_mut().unwrap().topology = Some(Snapshot(vec![]));
            if orphaned {
                guard.persist()?;
                drop(guard);
                guard = DisplayGuard::new(path.clone());
            } else {
                guard.saved.as_mut().unwrap().private_target = Some("private display".into());
            }
            assert!(
                guard
                    .finish_with(
                        false,
                        || bail!("lock not confirmed"),
                        |_, _| panic!("early reveal")
                    )
                    .is_err()
            );
            assert!(path.exists());
            let confirmed = std::cell::Cell::new(false);
            guard.finish_with(
                false,
                || {
                    confirmed.set(true);
                    Ok(())
                },
                |_, locked| {
                    assert!(confirmed.get() && locked);
                    Ok(None)
                },
            )?;
            assert!(!path.exists());
        }
        Ok(())
    }

    fn fixture_watcher(marker: &Path) -> Result<crate::watchdog::Watchdog> {
        let mut command = std::process::Command::new("powershell.exe");
        // Model only lifetime and pipe messages. This child has no display or lock calls.
        command.args(["-NoProfile","-NonInteractive","-Command",
            "$o=[Console]::OpenStandardOutput();$o.WriteByte(82);$o.Flush();$v=[Console]::OpenStandardInput().ReadByte();[IO.File]::WriteAllText($env:DESK_WATCH_TEST_RESULT,[string]$v)"])
            .env("DESK_WATCH_TEST_RESULT",marker);
        crate::watchdog::Watchdog::start(command)
    }

    #[test]
    fn session_watcher_survives_privacy_toggles_and_disarms_only_after_confirmed_finish() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("display.json");
        let result = dir.path().join("pipe-result");
        let mut guard = DisplayGuard::new(path.clone());
        guard.begin_with(|_, _| fixture_watcher(&result)).unwrap();
        for _ in 0..2 {
            guard
                .begin_with(|_, _| panic!("duplicate watcher"))
                .unwrap();
            guard.saved.as_mut().unwrap().topology = Some(Snapshot(vec![]));
            guard.saved.as_mut().unwrap().private_target = Some("fixture".into());
            guard.disable_with(|_| Ok(())).unwrap();
            assert!(!guard.privacy_active() && guard.watchdog.as_mut().unwrap().alive());
            assert!(!result.exists());
        }
        assert!(
            guard
                .finish_with(
                    true,
                    || bail!("lock unconfirmed"),
                    |_, _| panic!("early reveal")
                )
                .is_err()
        );
        assert!(guard.watchdog.as_mut().unwrap().alive() && !result.exists());
        guard.finish_with(true, || Ok(()), |_, _| Ok(None)).unwrap();
        assert_eq!(fs::read_to_string(result).unwrap(), "68");
        assert!(!path.exists() && guard.watchdog.is_none());
    }

    #[test]
    fn ordinary_host_loss_wakes_watcher_and_unarmed_session_cannot_proceed() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ordinary.json");
        let result = dir.path().join("pipe-result");
        let mut guard = DisplayGuard::new(path.clone());
        assert!(guard.begin_with(|_, _| bail!("helper missing")).is_err());
        assert!(!path.exists());
        guard.begin_with(|_, _| fixture_watcher(&result)).unwrap();
        drop(guard);
        let deadline = Instant::now() + Duration::from_secs(4);
        while fs::read_to_string(&result).ok().as_deref() != Some("-1") && Instant::now() < deadline
        {
            thread::sleep(Duration::from_millis(20));
        }
        assert!(path.exists());
        assert_eq!(fs::read_to_string(result).unwrap(), "-1");
    }

    #[test]
    fn changed_hardware_archives_original_without_rearming_stale_recovery() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("display.json");
        let mut guard = DisplayGuard::new(path.clone());
        guard.record_session().unwrap();
        let j = guard.saved.as_mut().unwrap();
        let generation = j.generation.clone();
        j.topology = Some(Snapshot(vec![]));
        guard
            .finish_with(
                true,
                || Ok(()),
                |_, locked| {
                    assert!(locked);
                    Ok(Some("one monitor missing".into()))
                },
            )
            .unwrap();
        let backup = path.with_extension(format!("degraded-{generation}.json"));
        let archive: serde_json::Value =
            serde_json::from_reader(File::open(backup).unwrap()).unwrap();
        assert_eq!(archive["original"]["generation"], generation);
        assert!(
            guard
                .take_recovery_notice()
                .unwrap()
                .contains("one monitor missing")
        );
        assert!(!path.exists());
        let mut restarted = DisplayGuard::new(path);
        restarted.recover_orphan().unwrap();
        assert!(!restarted.recovery_pending());
    }
    #[test]
    fn reconnect_window_cannot_be_extended_or_revived() {
        let mut guard = DisplayGuard::new(PathBuf::from("unused"));
        let now = Instant::now();
        guard.disconnected(Duration::from_secs(900));
        let first = guard.deadline.unwrap();
        assert!(first <= Instant::now() + MAX_GRACE && first >= now + MAX_GRACE);
        guard.disconnected(MAX_GRACE);
        assert_eq!(guard.deadline, Some(first));
        guard.reconnected();
        assert!(!guard.recovery_pending() && guard.deadline.is_none());
        guard.disconnected(Duration::ZERO);
        guard.reconnected();
        assert!(guard.recovery_pending());
    }

    #[test]
    fn lock_failure_and_restore_failure_preserve_recovery_until_success() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("recovery.json");
        let mut guard = DisplayGuard::new(path.clone());
        guard.record_session().unwrap();
        guard.saved.as_mut().unwrap().topology = Some(Snapshot(vec![]));
        guard.persist().unwrap();
        assert!(
            guard
                .finish_with(
                    true,
                    || bail!("lock unconfirmed"),
                    |_, _| panic!("must not restore")
                )
                .is_err()
        );
        assert!(path.exists() && guard.recovery_pending());
        let locked = std::cell::Cell::new(false);
        assert!(
            guard
                .finish_with(
                    true,
                    || {
                        locked.set(true);
                        Ok(())
                    },
                    |_, require| {
                        assert!(locked.get() && require);
                        bail!("unplugged")
                    }
                )
                .is_err()
        );
        assert!(path.exists() && guard.recovery_pending());
        guard.finish_with(true, || Ok(()), |_, _| Ok(None)).unwrap();
        assert!(!path.exists() && !guard.recovery_pending());
    }

    #[test]
    fn explicit_reveal_retains_crash_journal_and_is_unavailable_during_grace() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("display.json");
        let mut guard = DisplayGuard::new(path.clone());
        guard.record_session().unwrap();
        let journal = guard.saved.as_mut().unwrap();
        journal.topology = Some(Snapshot(vec![]));
        journal.private_target = Some("fixture".into());
        guard.persist().unwrap();
        guard.disconnected(MAX_GRACE);
        assert!(
            guard
                .disable_with(|_| panic!("must not reveal disconnected session"))
                .is_err()
        );
        guard.reconnected();
        guard.disable_with(|_| Ok(())).unwrap();
        assert!(!guard.privacy_active());
        drop(guard);
        let mut restarted = DisplayGuard::new(path);
        restarted.recover_orphan().unwrap();
        assert!(restarted.recovery_pending() && !restarted.privacy_active());
    }

    #[test]
    fn second_process_cannot_steal_a_journal_and_crash_arms_recovery() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("display.json");
        let mut owner = DisplayGuard::new(path.clone());
        owner.record_session().unwrap();
        let mut other = DisplayGuard::new(path);
        assert!(other.record_session().is_err());
        drop(owner);
        other.recover_orphan().unwrap();
        assert!(other.recovery_pending());
        assert!(other.record_session().is_err());
    }
}
