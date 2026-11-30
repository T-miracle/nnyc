use super::*;
use crate::lock_console::{Input, Picture};
use std::sync::Arc;
use uuid::Uuid;

/// Negotiation can start while Windows is switching desktops. Retry the display
/// request on the first usable state, and wake again when a live desktop locks.
fn needs_display_wake(
    previous: Option<DesktopState>,
    next: DesktopState,
    requested: Option<bool>,
) -> bool {
    (next == DesktopState::Interactive || next.native_console())
        && previous != Some(next)
        && (requested != Some(true) || (next.native_console() && previous.is_some()))
}

impl Engine {
    /// Wake only the enrolled physical user's display after the host has accepted the
    /// connection. A privacy session must never illuminate a physical output.
    pub(super) fn wake_host_display(&mut self, state: DesktopState) {
        if !self.lab
            && self.s.allow
            && !self.s.privacy
            && !self.guard.privacy_active()
            && (state == DesktopState::Interactive || state.native_console())
            && self.live.as_ref().is_some_and(|s| s.host && s.armed)
        {
            let requested = desk_windows::wake_display();
            self.live.as_mut().unwrap().display_wake_requested = Some(requested);
            let stage = if requested {
                "display_wake_requested"
            } else {
                "display_wake_failed"
            };
            self.record_phase("local", stage);
        } else if let Some(live) = self.live.as_mut() {
            live.display_wake_requested = None;
        }
    }
    pub(super) fn current_desktop(&self) -> DesktopState {
        if self.lab {
            DesktopState::Interactive
        } else if self.s.prelogin && !self.boot_session_active() {
            DesktopState::InactiveSession
        } else {
            desk_windows::desktop_state()
        }
    }
    pub(super) fn boot_session_active(&self) -> bool {
        desk_windows::console::physical_session().ok()
            .is_some_and(|id| desk_windows::console_username(id).is_ok_and(|user| user.is_empty()))
    }
    pub(crate) fn clear_lock_view(&mut self) {
        if let Some(live) = self.live.as_mut() {
            live.lock_read_retries = 0;
            live.lock_read_retry_at = None;
            live.lock_frames.last_paint = None;
            live.console_host = None;
        }
        self.view.lock_epoch = None;
        self.view.lock_picture = None;
        self.view.lock_opening = false;
        self.view.lock_visible = false;
        self.view.lock_message.clear();
    }

    pub(super) fn host_desktop_changed(&mut self, state: DesktopState) -> Result<()> {
        ensure!(!self.s.prelogin || state != DesktopState::Interactive, "等待普通用户进程接管桌面");
        if needs_display_wake(
            self.view.desktop_state,
            state,
            self.live.as_ref().and_then(|s| s.display_wake_requested),
        ) {
            self.wake_host_display(state);
        }
        self.clear_lock_view();
        // Display isolation must succeed before the native console becomes available.
        let lock_privacy =
            if state.native_console() && self.s.privacy && !self.guard.privacy_active() {
                self.arm_privacy_output()
            } else {
                Ok(())
            };
        let live = self.live.as_mut().context("没有会话")?;
        live.challenge = None;
        live.frame_ack = false;
        live.switch_request = None;
        let previously_paused = live.desktop_paused;
        let secure = state != DesktopState::Interactive;
        live.desktop_paused = secure;
        self.view.control_ready = false;
        self.view.cursor_shape = None;
        self.view.secure = secure;
        self.view.desktop_state = Some(state);
        if secure {
            live.desktop_confirmed = false;
            // Keep any existing privacy reconnect grace. Only a confirmed frame
            // may release it, even if the new connection reports a locked console.
            live.ready_deadline = None;
            if !previously_paused {
                self.worker(json!({"type":"pause_desktop"}))?;
            }
            let _ = self.input.release_all();
            self.cancel_transfers();
            self.last_clip = None;
            self.clipboard_revision = None;
            if state.native_console() {
                // Retain the requested physical-display isolation while Windows is locked.
                let eligible = if self.s.privacy || self.guard.privacy_active() {
                    lock_privacy
                        .and_then(|_| self.guard.verify_privacy())
                        .context("Windows 尚未允许隔离实体屏，请先在笔记本本地解锁。")
                } else {
                    Ok(())
                };
                match eligible {
                    Err(reason) => self.view.lock_message = reason.to_string(),
                    Ok(()) => self.view.lock_epoch = Some(Uuid::new_v4()),
                }
            }
        }
        if !secure && previously_paused && self.s.privacy && !self.guard.privacy_active() {
            // Isolate before the first post-unlock capture and any new frame acknowledgement.
            self.arm_privacy_output()?;
        }
        self.data(
            json!({"op":"desktop","secure":secure,"state":state,"lock_epoch":self.view.lock_epoch,"lock_notice":self.view.lock_message,
                "display_wake_requested":self.live.as_ref().and_then(|s|s.display_wake_requested),
            "video_limits":true,"display_switch_v2":true,"max_video_kbps":desk_stream_settings::MAX_KBPS}),
        )?;
        if secure {
            return Ok(());
        }
        if previously_paused {
            // Resolve the current physical output again after the desktop switch.
            let (device, hz) = if self.lab {
                let (id, hz) = lab_display(&self.live.as_ref().unwrap().selected);
                (id.to_owned(), hz)
            } else {
                let monitor = self.chosen_monitor().or_else(|_| {
                    if self.s.privacy {
                        self.guard.verify_privacy()?;
                    } else {
                        self.live.as_mut().unwrap().selected.clear();
                    }
                    self.chosen_monitor()
                })?;
                (monitor.id, desk_stream_settings::nominal_hz(monitor.current_hz).min(desk_stream_settings::MAX_FPS))
            };
            let live = self.live.as_mut().unwrap();
            live.selected.clone_from(&device);
            live.display_epoch = live.display_epoch.checked_add(1).context("显示序号溢出")?;
            let epoch = live.display_epoch;
            self.worker(json!({"type":"resume_desktop","device":device,"max_fps":hz,"epoch":epoch}))?;
        }
        self.request_frame_ack()?;
        self.monitor_info()
    }

    pub(super) fn viewer_desktop_changed(&mut self, p: &Value) -> Result<()> {
        // Older hosts only send the boolean. Keep their existing frame handshake.
        let Some(value) = p.get("state") else {
            if self.view.secure && p["secure"] == false {
                self.reset_clipboard_baseline();
            }
            return Ok(());
        };
        let state: DesktopState = serde_json::from_value(value.clone())?;
        ensure!(
            p["secure"].as_bool() == Some(state != DesktopState::Interactive),
            "无效的远端桌面状态"
        );
        let nonce = if state.native_console() {
            serde_json::from_value(p["lock_epoch"].clone())?
        } else {
            None
        };
        if nonce.is_some()
            && self.view.desktop_state == Some(state)
            && self.view.lock_epoch == nonce
        {
            return Ok(());
        }
        let was_locked = self.view.secure;
        // WTS can report an inactive console before the service announces the
        // process handoff. Retain pixels before revoking the old input epoch.
        if self.view.lock_visible && let Some(live) = self.live.as_ref()
            && !live.host && live.login_handoff
            && let Some(picture) = self.view.lock_picture.clone() {
            self.view.login_transition = Some(crate::runtime::LoginTransition { peer: live.peer.clone(), picture });
        }
        self.clear_lock_view();
        self.view.desktop_state = Some(state);
        self.view.waiting_unlock_frame = (was_locked || self.view.waiting_unlock_frame) && state == DesktopState::Interactive;
        self.view.lock_epoch = nonce;
        if state.native_console() && nonce.is_none() {
            self.view.login_transition = None;
            self.view.lock_message = p["lock_notice"]
                .as_str()
                .unwrap_or_default()
                .chars()
                .take(160)
                .collect();
        }
        self.view.control_ready = false;
        self.view.input_on_present = false;
        self.view.switching_to = None;
        self.view.cursor_shape = None;
        let session = self.live.as_mut().context("没有会话")?;
        // Learn the boot role with its first desktop notice, before a final
        // handoff notification can be delayed behind picture data.
        if state == DesktopState::SignIn { session.login_handoff = true; }
        if state != DesktopState::Interactive || was_locked {
            session.desktop_confirmed = false;
        }
        session.challenge = None;
        session.switch_request = None;
        session.ack_sent = false;
        if was_locked && state == DesktopState::Interactive {
            self.view.status = WAITING_FOR_CONTROL.into();
        }
        Ok(())
    }

    fn validate_lock_epoch(&self, epoch: Uuid) -> Result<()> {
        ensure!(
            self.live
                .as_ref()
                .is_some_and(|s| s.channel && !s.host)
                && self.view.desktop_state.is_some_and(DesktopState::native_console)
                && self.view.secure
                && self.view.lock_epoch == Some(epoch),
            "此锁屏会话已结束"
        );
        Ok(())
    }
    pub(crate) fn open_lock_view(&mut self, epoch: Uuid) -> Result<()> {
        self.validate_lock_epoch(epoch)?;
        if self.view.lock_opening || self.view.lock_picture.is_some() {
            return Ok(());
        }
        self.data(json!({"op":"lock_open","epoch":epoch,"detail_v2":true}))?;
        self.live.as_mut().unwrap().lock_read_retry_at = None;
        self.view.lock_opening = true;
        self.view.lock_message = "正在读取笔记本的 Windows 登录页…".into();
        Ok(())
    }
    pub(crate) fn send_lock_input(
        &self,
        epoch: Uuid,
        layout_id: Option<Uuid>,
        input: Input,
    ) -> Result<()> {
        self.validate_lock_epoch(epoch)?;
        ensure!(self.view.lock_visible, "正在等候真实锁屏画面");
        let picture = self
            .view
            .lock_picture
            .as_ref()
            .context("正在等候真实锁屏画面")?;
        ensure!(
            layout_id == picture.geometry.map(|g| g.id),
            "登录屏已切换，请在当前画面操作"
        );
        self.data(json!({"op":"lock_input","epoch":epoch,"layout_id":layout_id,"input":picture.map_input(input)}))
    }
    pub(crate) fn lock_presented(&mut self, epoch: Uuid, serial: u64) -> Result<()> {
        self.validate_lock_epoch(epoch)?;
        ensure!(
            self.view
                .lock_picture
                .as_ref()
                .is_some_and(|p| p.serial == serial),
            "锁屏画面已更换"
        );
        let layout = self
            .view
            .lock_picture
            .as_ref()
            .and_then(|p| p.geometry.map(|g| g.id));
        self.data(json!({"op":"lock_presented","epoch":epoch,"serial":serial,"layout_id":layout}))?;
        let stats = &mut self.live.as_mut().unwrap().lock_frames;
        let frame = (epoch, layout, serial);
        if stats.last_paint != Some(frame) {
            stats.painted += 1;
            stats.last_paint = Some(frame);
        }
        self.view.lock_visible = true;
        self.redial = None;
        Ok(())
    }
    pub(super) fn lock_message(&mut self, op: &str, p: &Value) -> Result<()> {
        let epoch: Uuid = serde_json::from_value(p["epoch"].clone())?;
        if self.live.as_ref().is_some_and(|live| live.host) {
            return self.host_lock_message(op, p, epoch);
        }
        self.validate_lock_epoch(epoch)?;
        match op {
            "lock_frame" if self.view.lock_opening => {
                let serial = p["serial"]
                    .as_u64()
                    .filter(|s| *s > 0)
                    .context("无效的锁屏画面序号")?;
                let legacy = (p["monitor_view_v1"] != true).then_some(self.view.screens.as_slice());
                let geometry: Option<crate::lock_console::FrameGeometry> =
                    serde_json::from_value(p["geometry"].clone())?;
                let picture = if let Some(value) = p.get("patch") {
                    let result = (|| -> Result<Picture> {
                        let prior = self
                            .view
                            .lock_picture
                            .as_ref()
                            .context("正在等待完整锁屏画面")?;
                        prior.with_patch(
                            &serde_json::from_value(value.clone())?,
                            serial,
                            geometry.context("无效的锁屏区域")?,
                        )
                    })();
                    match result {
                        Ok(picture) => picture,
                        Err(_) => {
                            self.view.lock_picture = None;
                            self.view.lock_visible = false;
                            self.data(json!({"op":"lock_full","epoch":epoch,"serial":serial}))?;
                            return Ok(());
                        }
                    }
                } else {
                    let mut picture = Picture::decode(field(p, "jpeg")?, serial, legacy)?;
                    picture.geometry = geometry;
                    picture
                };
                if self
                    .view
                    .lock_picture
                    .as_ref()
                    .is_none_or(|old| !old.same_coordinates(&picture))
                {
                    self.view.lock_visible = false;
                }
                self.view.lock_picture = Some(Arc::new(picture));
                self.view.login_transition = None;
                let live = self.live.as_mut().unwrap();
                live.lock_read_retries = 0;
                if p.get("patch").is_some() {
                    live.lock_frames.patches += 1;
                } else {
                    live.lock_frames.full += 1;
                }
                self.view.lock_message.clear();
            }
            "lock_error" => {
                self.view.login_transition = None;
                self.view.lock_picture = None;
                self.view.lock_opening = false;
                self.view.lock_visible = false;
                self.view.lock_message = field(p, "message")?.chars().take(160).collect();
                let live = self.live.as_mut().unwrap();
                if p["retryable"] == true && live.lock_read_retries < 3 {
                    live.lock_read_retry_at =
                        Some(Instant::now() + Duration::from_secs(1 << live.lock_read_retries));
                    live.lock_read_retries += 1;
                    self.view.lock_message.push_str("，正在重新读取登录页…");
                }
            }
            _ => bail!("锁屏操作不适用于当前会话"),
        }
        Ok(())
    }


}

impl Engine {
    fn host_lock_message(&mut self, op: &str, payload: &Value, epoch: Uuid) -> Result<()> {
        ensure!(self.s.allow && !self.lab && self.view.secure
            && self.view.desktop_state.is_some_and(DesktopState::native_console)
            && self.view.lock_epoch == Some(epoch)
            && self.live.as_ref().is_some_and(|live| live.host && live.channel && live.armed),
            "此 Windows 登录会话已结束");
        ensure!(self.current_desktop().native_console(), "Windows 桌面正在切换");
        let private_display = self.s.privacy || self.guard.privacy_active();
        let live = self.live.as_mut().unwrap();
        match op {
            "lock_open" | "lock_full" => {
                if op == "lock_full" { live.console_host = None; }
                if live.console_host.is_none() {
                    // Windows presents sign-in on its primary monitor. Preserve an explicitly
                    // isolated virtual output only while the privacy guard owns that topology.
                    let device = if private_display { live.selected.clone() } else { String::new() };
                    live.console_host = Some(crate::lock_console::host::Host::start(device)?);
                }
            }
            "lock_presented" => {
                let serial = payload["serial"].as_u64().context("无效的登录屏回执")?;
                let layout = serde_json::from_value(payload["layout_id"].clone())?;
                live.console_host.as_mut().context("登录页尚未打开")?.presented(serial, layout)?;
                live.lock_frames.painted += 1;
            }
            "lock_input" => {
                let layout = serde_json::from_value(payload["layout_id"].clone())?;
                let input = serde_json::from_value(payload["input"].clone())?;
                live.console_host.as_ref().context("登录页尚未打开")?.input(layout, input)?;
            }
            _ => bail!("未知的登录屏操作"),
        }
        Ok(())
    }

    pub(crate) fn poll_native_console(&mut self) {
        let Some(epoch) = self.view.lock_epoch else { return; };
        let Some(console) = self.live.as_mut().and_then(|live| live.console_host.as_mut()) else { return; };
        let message = match console.next() {
            Ok(Some((serial, frame))) => {
                let mut message = json!({"op":"lock_frame","epoch":epoch,"serial":serial,
                    "geometry":frame.geometry,"monitor_view_v1":true});
                if let Some(patch) = frame.patch {
                    self.live.as_mut().unwrap().lock_frames.patches += 1;
                    message["patch"] = json!({"base":serial - 1,"x":patch.x,"y":patch.y,"png":patch.png});
                } else {
                    self.live.as_mut().unwrap().lock_frames.full += 1;
                    message["jpeg"] = json!(frame.jpeg);
                }
                message
            }
            Ok(None) => return,
            Err(error) => {
                self.live.as_mut().unwrap().console_host = None;
                let state = self.current_desktop();
                if !state.native_console() {
                    if let Err(problem) = self.host_desktop_changed(state) {
                        self.end(SessionStop::Interrupted, &format!("恢复 Windows 桌面失败，正在重新连接：{problem}"));
                    }
                    return;
                }
                json!({"op":"lock_error","epoch":epoch,"message":error.to_string(),"retryable":true})
            }
        };
        if let Err(error) = self.data(message) {
            self.live.as_mut().unwrap().console_host = None;
            self.view.status = format!("登录页传输失败：{error}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wake_retries_when_windows_becomes_available_without_repeating_a_successful_request() {
        use DesktopState::*;
        assert!(needs_display_wake(None, Locked, None));
        assert!(!needs_display_wake(None, Locked, Some(true)));
        assert!(needs_display_wake(
            Some(ProtectedOrUnavailable),
            Locked,
            Some(true)
        ));
        assert!(needs_display_wake(Some(InactiveSession), Interactive, None));
        assert!(!needs_display_wake(
            Some(Interactive),
            ProtectedOrUnavailable,
            None
        ));
        assert!(!needs_display_wake(Some(Locked), Locked, Some(true)));
    }
}
