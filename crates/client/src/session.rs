use crate::{
    network::field,
    runtime::{Connection, Engine, HostVideo, Report},
    worker::Worker,
};
use anyhow::{Context, Result, bail, ensure};
use desk_client::transfer::Wire;
use desk_windows::{Mode, modes, monitors};
use serde_json::{Value, json};
use std::io::Write;
use std::time::{Duration, Instant};

// A cold GStreamer worker may probe several codecs before it can even start ICE.
const NEGOTIATION_TIMEOUT: Duration = Duration::from_secs(60);
const FRAME_TIMEOUT: Duration = Duration::from_secs(15);

impl Connection {
    pub(super) fn begin_negotiation(&mut self, now: Instant, privacy: bool) {
        self.ready_deadline = Some(
            now + if privacy {
                FRAME_TIMEOUT
            } else {
                NEGOTIATION_TIMEOUT
            },
        );
    }
}

impl Engine {
    /// Emit a metadata-only milestone. A full diagnostic disk must not interrupt negotiation.
    pub(super) fn record_phase(&mut self, direction: &'static str, stage: &'static str) {
        let (Some(report), Some(live)) = (&mut self.report, &self.live) else {
            return;
        };
        let (entry, file) = match report {
            Report::Gui(file) => ("gui-phase", file),
            Report::Console(file) => ("console-phase", file),
        };
        let row = json!({
            "format":1, "entry":entry, "session":live.id, "host":live.host,
            "direction":direction, "stage":stage,
            "at_ms":std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_millis() as u64,
        });
        if let Err(error) = writeln!(file, "{row}") {
            self.report = None;
            eprintln!("Session phase report write failed: {error}");
        }
    }
    /// Only allow listed media counters into the optional GUI report. The signalling payload,
    /// input events, office data and screen pixels are never serialized here.
    fn record_stats(&mut self, stats: &Value) -> Result<()> {
        let (Some(Report::Gui(file)), Some(live)) = (&mut self.report, &self.live) else {
            return Ok(());
        };
        let mut row = json!({
            "format":1, "entry":"gui", "session":live.id, "host":live.host,
            "device":self.s.device, "peer":live.peer, "control_ready":self.view.control_ready,
            "secure":self.view.secure, "host_video":self.view.host_video,
            "at_ms":std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?.as_millis() as u64,
        });
        for key in [
            "path",
            "frames",
            "decoded_frames",
            "audio_buffers",
            "non_silent_audio_buffers",
            "width",
            "height",
            "source_width",
            "source_height",
            "capture_fps",
            "fps",
            "decoder",
            "rtt_ms",
            "kbps",
            "packets_received",
            "packets_lost",
        ] {
            if let Some(value) = stats.get(key) {
                row[key] = value.clone();
            }
        }
        let mut line = serde_json::to_vec(&row)?;
        line.push(b'\n');
        file.write_all(&line)?;
        Ok(())
    }
    pub fn cancel_transfers(&mut self) {
        self.next_ack.clear();
        for message in self.files.cancel_all() {
            let _ = self.data(json!({"op":"file","message":message}));
        }
    }
    fn chosen_monitor(&self) -> Result<desk_windows::Monitor> {
        let all = monitors()?;
        let selected = self
            .live
            .as_ref()
            .map(|s| s.selected.as_str())
            .unwrap_or("");
        if !selected.is_empty() {
            return all
                .into_iter()
                .find(|m| m.id == selected)
                .context("选中的显示输出已断开");
        }
        all.iter()
            .find(|m| m.primary)
            .or_else(|| all.first())
            .cloned()
            .context("没有活动的显示输出")
    }
    fn monitor_info(&mut self) -> Result<()> {
        if self.lab {
            let id = "loopback-test";
            self.live.as_mut().context("没有会话")?.selected = id.into();
            return self.data(json!({"op":"screens","list":[{"id":id,"name":"本机测试画面","width":1920,"height":1080,"primary":true}],"selected":id,"modes":[],"privacy":false}));
        }
        let all = monitors()?;
        let selected = &self.live.as_ref().context("没有会话")?.selected;
        ensure!(
            all.iter().any(|m| &m.id == selected),
            "所采集的显示输出已断开"
        );
        // The capture target is known. Some drivers cannot enumerate its optional desktop modes.
        let available = modes(selected);
        self.data(json!({"op":"screens","list":all,"selected":selected,"modes":available.as_deref().unwrap_or_default(),"privacy":self.guard.privacy_active()}))?;
        if let Err(error) = available {
            self.data(json!({"op":"notice","message":format!("无法列出桌面分辨率：{error}")}))?;
        }
        Ok(())
    }
    pub fn configure_privacy(&mut self, enabled: bool) -> Result<()> {
        ensure!(!self.lab, "单机测试配置禁止修改现场显示拓扑");
        if self.live.as_ref().is_some_and(|s| s.worker.is_some()) {
            self.input.release_all()?;
        }
        if enabled {
            let v = monitors()?
                .into_iter()
                .find(|m| m.virtual_display)
                .context("请先安装并启用签名虚拟显示器")?;
            if !self.guard.privacy_active() {
                self.guard.privacy(&v.id)?;
            }
            self.guard.verify_privacy()?;
            if let Some(s) = self.live.as_mut() {
                s.selected = v.id;
                s.frame_ack = false;
            }
        } else if self.guard.privacy_active() {
            self.guard.disable_privacy()?;
        }
        if self.live.as_ref().is_some_and(|s| s.worker.is_some()) {
            let mon = if enabled {
                self.chosen_monitor()?
            } else {
                monitors()?
                    .into_iter()
                    .find(|m| m.primary)
                    .context("恢复后没有主显示器")?
            };
            self.switch_capture(mon.id)?;
        }
        Ok(())
    }
    fn switch_capture(&mut self, device: String) -> Result<()> {
        let session = self.live.as_mut().context("没有会话")?;
        session.selected = device;
        session.frame_ack = false;
        // A fresh authorized session owns its own ICE transport, decoder and sink counter.
        // Delayed frames from the old display can never acknowledge the new output.
        self.interrupt("正在切换显示输出并重新校验画面");
        Ok(())
    }
    fn request_frame_ack(&mut self) -> Result<()> {
        let nonce = uuid::Uuid::new_v4().to_string();
        self.data(json!({"op":"frame_check","nonce":nonce}))?;
        let live = self.live.as_mut().context("没有会话")?;
        let deadline = Instant::now() + FRAME_TIMEOUT;
        live.ready_deadline = Some(if self.s.privacy || self.guard.privacy_active() {
            live.ready_deadline.unwrap_or(deadline).min(deadline)
        } else {
            deadline
        });
        live.challenge = Some(nonce);
        Ok(())
    }
    pub fn start_media(&mut self, host: bool, ice: &Value) -> Result<()> {
        ensure!(!host || !self.view.viewer_only, "该端点只允许作为主控");
        let started = Instant::now();
        if host && let Some(grace) = &self.grace {
            let session = self.live.as_mut().context("没有会话")?;
            ensure!(
                session.peer == grace.peer && Instant::now() < grace.until,
                "重连授权已失效"
            );
            session.selected.clone_from(&grace.screen);
            ensure!(
                self.lab
                    || self.s.privacy
                    || session.selected.is_empty()
                    || monitors()?.iter().any(|m| m.id == session.selected),
                "上次选择的显示输出已断开"
            );
        }
        if host && !self.lab {
            ensure!(
                !self.s.privacy
                    || self.guard.privacy_active()
                    || desk_windows::has_privacy_display()?,
                "无法开启防窥，请在被控机检查签名虚拟显示器"
            );
            self.guard.begin_session()?;
            self.live.as_mut().unwrap().armed = true;
            if self.s.privacy {
                self.configure_privacy(true)?;
            }
        }
        let mon = if host && !self.lab {
            Some(self.chosen_monitor()?)
        } else {
            None
        };
        let profile = if self.s.relay || (host && self.s.force_software) {
            "low"
        } else {
            "balanced"
        };
        let mut cfg = json!({"type":"init","profile":profile,"force_software":self.s.force_software,"ice_servers":ice,
            "relay_only":self.s.relay,"hwnd":if host{0}else{self.hwnd},"headless":self.lab && self.hwnd==0 && !host,"test_source":self.lab && host});
        if let Some(m) = mon {
            cfg["device"] = json!(m.id);
            self.live.as_mut().unwrap().selected = m.id;
        }
        let worker = Worker::start(host, cfg)?;
        let live = self.live.as_mut().unwrap();
        for msg in live.pending_signals.drain(..) {
            worker.send(msg)?;
        }
        live.worker = Some(worker);
        if host {
            live.begin_negotiation(started, self.s.privacy || self.guard.privacy_active());
        }
        live.relay_reduced = self.s.relay;
        self.view.muted = false;
        self.view.quality = profile.into();
        self.view.rendered = 0;
        self.view.stats = Value::Null;
        self.last_clip = if self.lab {
            self.lab_clip.clone()
        } else {
            desk_windows::clipboard_get().unwrap_or_default()
        };
        Ok(())
    }
    pub fn media_event(&mut self, v: Value) -> Result<()> {
        let Some(live) = &self.live else {
            return Ok(());
        };
        let id = live.id.clone();
        let host = live.host;
        match v["type"].as_str().unwrap_or("") {
            "ready" => self.record_phase("local", "media_ready"),
            "sdp"=>self.signal(json!({"type":"signal","session_id":id,"data":{"type":v["kind"],"sdp":v["sdp"]}}))?,
            "ice"=>self.signal(json!({"type":"signal","session_id":id,"data":{"type":"candidate","candidate":{"candidate":v["candidate"],"sdpMLineIndex":v["mline"]}}}))?,
            "channel" => {
                let open = v["open"].as_bool().unwrap_or(false);
                if open != live.channel {
                    self.record_phase("local", if open { "channel_open" } else { "channel_closed" });
                }
                self.channel_changed(open);
            },
            "state"=>{self.view.status=format!("媒体连接 · {}",v["state"].as_str().unwrap_or(""));if matches!(v["state"].as_str(),Some("failed"|"disconnected")){self.interrupt("媒体连接中断，正在等待重连");}}
            "stats"=>{
                self.view.stats=v.clone();
                if host && live.channel && v["encoder"].is_string() {
                    let capture = HostVideo::read(&v)?;
                    if Some(&capture) != self.view.host_video.as_ref() {
                        let mut msg = serde_json::to_value(&capture)?;
                        msg["op"] = json!("capture_state");
                        self.data(msg)?;
                        if capture.compatibility {self.view.quality="low".into();}
                        self.view.host_video=Some(capture);
                    }
                }
                if v["path"]=="relay" && !self.live.as_ref().unwrap().relay_reduced {
                    self.live.as_mut().unwrap().relay_reduced=true;
                    self.view.quality="low".into();
                    if host {self.worker(json!({"type":"quality","profile":"low"}))?;}
                }
                if !host {
                    let session=self.live.as_mut().unwrap();
                    if session.channel && let Some(q)=session.adaptive.sample(v["packets_received"].as_u64().unwrap_or(0),v["packets_lost"].as_i64().unwrap_or(0).max(0) as u64,v["rtt_ms"].as_f64(),v["path"]=="relay"){
                        self.data(json!({"op":"quality","profile":q.name()}))?;
                    }
                    let frames=v["frames"].as_u64().unwrap_or(0);
                    if frames>self.view.rendered && self.live.as_ref().is_some_and(|s|s.channel && !s.ack_sent && s.challenge.is_some()) {
                        let nonce=&self.live.as_ref().unwrap().challenge;
                        self.data(json!({"op":"frame_ready","nonce":nonce}))?;self.live.as_mut().unwrap().ack_sent=true;
                        self.redial=None;
                    }
                    self.view.rendered=frames;
                }
                if let (Some(w),Some(h))=(v["width"].as_u64(),v["height"].as_u64())&& w>0&&h>0{self.view.width=w as u32;self.view.height=h as u32;}
                if let Err(error)=self.record_stats(&v) {
                    self.report = None;
                    return Err(error.context("会话测量文件写入失败"));
                }
            }
            "geometry"=>{if let (Some(w),Some(h))=(v["width"].as_u64(),v["height"].as_u64()){self.view.width=w as u32;self.view.height=h as u32;}
            }
            "data"=>{
                let payload=&v["payload"];
                if let Err(error)=self.inbound(payload) {
                    if host && matches!(payload["op"].as_str(),Some("monitor"|"mode"|"privacy"|"quality")) {
                        let _=self.data(json!({"op":"notice","message":error.to_string()}));
                    }
                    return Err(error);
                }
            }
            "worker_exit"=>self.interrupt(&format!("媒体进程已退出 {}",v["message"])),
            "error"=>{self.view.status=format!("媒体：{}",v["message"].as_str().unwrap_or("错误"));}
            _=>{}
        }
        Ok(())
    }
    fn channel_changed(&mut self, open: bool) {
        let live = self.live.as_mut().unwrap();
        if open == live.channel {
            return;
        }
        if !open {
            self.interrupt("控制通道已断开，正在等待重连");
            return;
        }
        live.channel = true;
        self.view.status = "远程桌面已连接".into();
        if live.host
            && !self.end_expired_handshake()
            && let Err(error) = self.open_host_channel()
        {
            self.end(&format!("无法确认被控桌面：{error:#}"));
        }
    }
    fn open_host_channel(&mut self) -> Result<()> {
        self.view.secure = !self.lab && !desk_windows::interactive_desktop();
        self.data(json!({"op":"desktop","secure":self.view.secure}))?;
        self.monitor_info()?;
        self.request_frame_ack()
    }
    fn inbound(&mut self, p: &Value) -> Result<()> {
        let live = self.live.as_ref().context("没有会话")?;
        let host = live.host;
        let op = field(p, "op")?;
        if op == "capture_state" && !host {
            let capture = HostVideo::read(p)?;
            if capture.compatibility {
                self.view.quality = "low".into();
            }
            self.view.host_video = Some(capture);
            return Ok(());
        }
        if op == "frame_ready" && host {
            if live
                .challenge
                .as_deref()
                .is_none_or(|expected| p["nonce"].as_str() != Some(expected))
            {
                return Ok(());
            }
            if self.end_expired_handshake() {
                return Ok(());
            }
            if self.s.privacy {
                self.guard.verify_privacy()?;
            }
            self.live.as_mut().unwrap().frame_ack = true;
            self.view.control_ready = true;
            self.live.as_mut().unwrap().ready_deadline = None;
            if self.grace.is_some() {
                self.guard.reconnected();
                self.grace = None;
            }
            self.data(json!({"op":"control_ready","nonce":p["nonce"]}))?;
            return Ok(());
        }
        if op == "frame_check" && !host {
            self.view.control_ready = false;
            let session = self.live.as_mut().unwrap();
            session.challenge = Some(field(p, "nonce")?.to_owned());
            session.ack_sent = false;
            return Ok(());
        }
        if op == "control_ready" && !host {
            self.view.control_ready = live.ack_sent
                && live
                    .challenge
                    .as_deref()
                    .is_some_and(|expected| p["nonce"].as_str() == Some(expected));
            return Ok(());
        }
        if op == "screens" && !host {
            self.view.screens = p["list"].as_array().cloned().unwrap_or_default();
            self.view.modes = p["modes"].as_array().cloned().unwrap_or_default();
            self.view.screen = field(p, "selected")?.into();
            self.view.privacy_active = p["privacy"].as_bool().unwrap_or(false);
            return Ok(());
        }
        if op == "desktop" && !host {
            self.view.secure = p["secure"].as_bool().unwrap_or(true);
            if self.view.secure {
                self.cancel_transfers();
            }
            return Ok(());
        }
        if op == "notice" {
            self.view.status = field(p, "message")?.to_string();
            return Ok(());
        }
        ensure!(
            self.lab || desk_windows::interactive_desktop(),
            "当前 Windows 桌面已暂停远程输入和办公数据"
        );
        if host && self.guard.privacy_active() {
            self.guard.verify_privacy()?;
            ensure!(live.frame_ack, "等待防窥画面确认");
        }
        match op {
            "file" => {
                ensure!(!self.view.secure, "安全桌面暂停文件传输");
                let msg: Wire = serde_json::from_value(p["message"].clone())?;
                let id = msg.id();
                if matches!(msg, Wire::Cancel { .. }) {
                    self.next_ack.retain(|(_, w)| w.id() != id);
                }
                match self.files.handle(msg) {
                    Ok(Some(w)) => {
                        if matches!(w, Wire::Ack { .. } | Wire::Chunk { .. })
                            && self.view.stats["path"] == "relay"
                        {
                            // Pace one chunk every 180 ms (~0.55 Mbit/s), leaving the relay to media.
                            self.next_ack
                                .push_back((Instant::now() + Duration::from_millis(180), w));
                        } else {
                            self.data(json!({"op":"file","message":w}))?;
                        }
                    }
                    Ok(None) => {}
                    Err(e) => {
                        self.files.cancel(id);
                        let _ = self.data(json!({"op":"file","message":Wire::Cancel{id}}));
                        return Err(e);
                    }
                }
            }
            "clip" => {
                ensure!(!self.view.secure, "安全桌面暂停剪贴板");
                let s = field(p, "text")?;
                ensure!(s.len() <= 48 * 1024, "文本过长");
                if s != self.last_clip {
                    if self.lab {
                        self.lab_clip = s.into();
                    } else {
                        desk_windows::clipboard_set(s)?;
                    }
                    self.last_clip = s.into();
                }
            }
            "quality" if host => {
                let profile = field(p, "profile")?;
                ensure!(matches!(profile, "high" | "balanced" | "low"), "未知画质");
                let chosen = if self.s.relay
                    || self.s.force_software
                    || self.view.stats["path"] == "relay"
                    || self.view.stats["compatibility"] == true
                {
                    "low"
                } else {
                    profile
                };
                self.worker(json!({"type":"quality","profile":chosen}))?;
                self.view.quality = chosen.into();
                self.data(json!({"op":"quality_state","profile":chosen}))?;
            }
            "quality_state" if !host => self.view.quality = field(p, "profile")?.into(),
            "monitor" if host => {
                let device = field(p, "device")?;
                let available = if self.lab {
                    device == "loopback-test"
                } else {
                    monitors()?.iter().any(|m| m.id == device)
                };
                ensure!(available, "显示器已断开");
                self.switch_capture(device.into())?;
            }
            "mode" if host => {
                ensure!(!self.lab, "测试配置已隔离显示更改");
                let sel = self.live.as_ref().unwrap().selected.clone();
                let mode: Mode = serde_json::from_value(p["mode"].clone())?;
                self.guard.set_mode(&sel, mode)?;
                self.monitor_info()?;
            }
            "privacy" if host => {
                let enabled = p["enabled"].as_bool().context("缺少开关")?;
                self.configure_privacy(enabled)?;
                self.s.privacy = enabled;
                self.s.save(&self.dir)?;
            }
            "key" | "point" | "button" | "wheel" | "release" if host => {
                ensure!(self.live.as_ref().unwrap().frame_ack, "等待视频帧确认");
                if self.lab {
                    self.view.status = format!("单机输入测试 · {op}");
                    return Ok(());
                }
                let screen = self.live.as_ref().unwrap().selected.clone();
                match op {
                    "key" => {
                        let vk = p["vk"].as_u64().context("缺少键码")?.try_into()?;
                        let down = p["down"].as_bool().context("缺少方向")?;
                        if let Some(ext) = p["extended"].as_bool() {
                            self.input.key_extended(vk, down, ext)?;
                        } else {
                            self.input.key(vk, down)?;
                        }
                    }
                    "point" => self.input.pointer(
                        &screen,
                        p["x"].as_f64().context("缺少 x")?,
                        p["y"].as_f64().context("缺少 y")?,
                    )?,
                    "button" => self.input.button(
                        field(p, "button")?,
                        p["down"].as_bool().context("缺少方向")?,
                    )?,
                    "wheel" => self.input.wheel(
                        p["dx"].as_i64().context("缺少 dx")?.clamp(-1200, 1200) as i32,
                        p["dy"].as_i64().context("缺少 dy")?.clamp(-1200, 1200) as i32,
                    )?,
                    _ => self.input.release_all()?,
                }
            }
            _ => bail!("拒绝非当前角色的控制消息 {op}"),
        }
        Ok(())
    }
    /// Both the timer and incoming handshake events enforce the original reconnect deadline.
    fn end_expired_handshake(&mut self) -> bool {
        let now = Instant::now();
        let reason = if self.grace.as_ref().is_some_and(|g| now >= g.until) {
            "重连超时，已结束控制"
        } else if let Some(live) = self
            .live
            .as_ref()
            .filter(|s| s.ready_deadline.is_some_and(|t| now >= t))
        {
            if live.challenge.is_some() {
                "接收端未确认画面，已结束控制"
            } else {
                "媒体协商超时，已结束控制"
            }
        } else {
            return false;
        };
        self.end(reason);
        true
    }
    pub fn timers(&mut self) {
        if let Some(event) = &self.stop_event
            && desk_windows::service_stop_requested(event).unwrap_or(true)
        {
            self.end("服务已关闭");
            self.quit = true;
            return;
        }
        self.end_expired_handshake();
        if let Some((peer, until, next)) = self.redial.clone() {
            let now = Instant::now();
            if now >= until {
                self.redial = None;
            } else if now >= next
                && self.live.is_none()
                && self.requested.is_empty()
                && self.wire.is_some()
            {
                if self
                    .signal(json!({"type":"connect","host_id":peer}))
                    .is_ok()
                {
                    self.requested = peer.clone();
                }
                self.redial = Some((peer, until, now + Duration::from_secs(2)));
            }
        }
        if !self.lab && !self.view.viewer_only {
            if let Err(e) = self.guard.tick() {
                self.last_guard_error = e.to_string();
                self.view.status = self.last_guard_error.clone();
            } else {
                self.last_guard_error.clear();
            }
            if let Some(notice) = self.guard.take_recovery_notice() {
                self.view.status = notice;
            }
            if self.guard.take_emergency() {
                self.end("本机已取回控制");
            }
        }
        if self
            .next_ack
            .front()
            .is_some_and(|(t, _)| Instant::now() >= *t)
        {
            if self.view.secure || (!self.lab && !desk_windows::interactive_desktop()) {
                self.cancel_transfers();
            } else if let Some((_, w)) = self.next_ack.pop_front() {
                let _ = self.data(json!({"op":"file","message":w}));
            }
        }
        if self.last_clip_poll.elapsed() < Duration::from_millis(450) {
            return;
        }
        self.last_clip_poll = Instant::now();
        if std::fs::remove_file(self.dir.join("activate-window")).is_ok() {
            self.view.activation = self.view.activation.wrapping_add(1);
        }
        if !self.lab
            && let Err(error) = self.input.retry_release()
        {
            self.view.status = format!("等待释放远端按键：{error}");
        }
        let Some(s) = self.live.as_ref().filter(|s| s.channel) else {
            return;
        };
        let host = s.host;
        let secure = !self.lab && !desk_windows::interactive_desktop();
        if host && self.view.secure != secure {
            self.view.secure = secure;
            let _ = self.data(json!({"op":"desktop","secure":secure}));
            if secure {
                let _ = self.input.release_all();
                self.cancel_transfers();
            }
        }
        if self.view.secure || secure {
            return;
        }
        let text = if self.lab {
            Some(self.lab_clip.clone())
        } else {
            desk_windows::clipboard_get().ok()
        };
        if let Some(text) = text.filter(|s| s.len() <= 48 * 1024 && s != &self.last_clip)
            && self.data(json!({"op":"clip","text":text})).is_ok()
        {
            self.last_clip = text;
        }
    }
}
