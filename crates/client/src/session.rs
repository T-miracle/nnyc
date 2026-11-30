use crate::{
    network::field,
    runtime::{Connection, Engine, HostVideo, INPUT_PAUSED, Report, SessionStop, WAITING_FOR_CONTROL},
    worker::{PreparedWorker, Worker},
};
use anyhow::{Context, Result, bail, ensure};
use desk_client::transfer::Wire;
use desk_windows::{Mode, modes, monitors};
use serde_json::{Value, json};
use std::io::Write;
use std::{collections::HashMap, sync::mpsc};
use std::time::{Duration, Instant};
use desk_windows::DesktopState;
mod lock_screen;

// A cold native media worker may probe several codecs before it can even start ICE.
const NEGOTIATION_TIMEOUT: Duration = Duration::from_secs(60);
const FRAME_TIMEOUT: Duration = Duration::from_secs(15);

// Isolated client fixtures exercise switching refresh capabilities without changing Windows.
const LAB_SCREENS: [(&str, u32); 2] = [("loopback-test", 120), ("loopback-test-60hz", 60)];

fn lab_display(selected: &str) -> (&'static str, u32) {
    LAB_SCREENS.iter().copied().find(|(id, _)| *id == selected).unwrap_or(LAB_SCREENS[0])
}

/// Windows enumerates every resolution on a display. Keep that query off the
/// input/handshake thread and publish its result only for the selected output.
#[derive(Default)]
pub(super) struct DisplayModes {
    cached: HashMap<String, (Instant, Vec<Mode>)>,
    jobs: HashMap<String, mpsc::Receiver<Result<Vec<Mode>>>>,
}
impl DisplayModes {
    fn for_switch(&mut self, device: &str) -> Result<Vec<Mode>> {
        if let Some((at, list)) = self.cached.get(device)
            && at.elapsed() < Duration::from_secs(30) { return Ok(list.clone()); }
        if !self.jobs.contains_key(device) {
            let (send, receive) = mpsc::channel();
            let id = device.to_owned();
            std::thread::Builder::new().name("Display modes".into()).spawn(move || {
                let _ = send.send(modes(&id));
            })?;
            self.jobs.insert(device.to_owned(), receive);
        }
        Ok(Vec::new())
    }
    fn poll(&mut self, selected: &str) -> Option<Result<Vec<Mode>>> {
        let mut current = None;
        self.jobs.retain(|id, job| {
            let result = match job.try_recv() {
                Ok(list) => list,
                Err(mpsc::TryRecvError::Empty) => return true,
                Err(mpsc::TryRecvError::Disconnected) => Err(anyhow::anyhow!("显示模式查询已停止")),
            };
            if let Ok(list) = &result { self.cached.insert(id.clone(), (Instant::now(), list.clone())); }
            if id == selected { current = Some(result); }
            false
        });
        current
    }
}

/// The isolated host exposes the positions at button transitions without injecting into Windows.
#[derive(Clone, Default, serde::Serialize, PartialEq)]
pub struct LabPointer {
    position: Option<[f64; 2]>,
    pressed_at: Option<[f64; 2]>,
    released_at: Option<[f64; 2]>,
    left_held: bool,
    presses: u64,
    releases: u64,
}

impl LabPointer {
    fn observe(&mut self, op: &str, payload: &Value) {
        match op {
            "point" => {
                self.position = payload["x"]
                    .as_f64()
                    .zip(payload["y"].as_f64())
                    .map(|(x, y)| [x, y]);
            }
            "button" if payload["button"] == "left" => match payload["down"].as_bool() {
                Some(true) => {
                    self.pressed_at = self.position;
                    self.left_held = true;
                    self.presses += 1;
                }
                Some(false) => {
                    self.released_at = self.position;
                    self.left_held = false;
                    self.releases += 1;
                }
                None => {}
            },
            "release" => self.left_held = false,
            _ => {}
        }
    }
}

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
        if let Some(live) = &mut self.live && live.host && !live.channel {
            if matches!(stage, "media_start_failed" | "media_start_blocked" | "media_worker_error" | "media_worker_exit" | "negotiation_timeout") {
                if !self.lab {
                    let previous = live.startup_stage;
                    let summary = json!({"version":env!("CARGO_PKG_VERSION"),"session":live.id,
                        "last_stage":previous,"failure":stage,"desktop":desk_windows::desktop_state()});
                    if let Ok(mut file) = tempfile::NamedTempFile::new_in(&self.dir)
                        && serde_json::to_writer(&mut file, &summary).is_ok() {
                        let _ = file.persist(self.dir.join("last-host-startup.json"));
                    }
                }
            } else if !matches!(stage, "candidate" | "answer") {
                live.startup_stage = stage;
            }
        }
        let (Some(report), Some(live)) = (&mut self.report, &self.live) else {
            return;
        };
        let (entry, file) = match report {
            Report::Gui(file) => ("gui-phase", file),
            Report::Console(file) => ("console-phase", file),
        };
        let mut row = json!({
            "format":1, "entry":entry, "session":live.id, "host":live.host,
            "direction":direction, "stage":stage,
            "at_ms":std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_millis() as u64,
        });
        if self.lab && entry == "gui-phase" { row["lab"] = true.into(); }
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
            "desktop_state":self.view.desktop_state, "lock_console_available":self.view.lock_epoch.is_some(),
            "lock_picture_presented":self.view.lock_visible,
            "lock_preview_size":self.view.lock_picture.as_ref().map(|p|[p.width,p.height]),
            "lock_geometry":self.view.lock_picture.as_ref().and_then(|p|p.geometry),
            "lock_full_frames":live.lock_frames.full,"lock_patch_frames":live.lock_frames.patches,
            "lock_painted_frames":live.lock_frames.painted,
            "display_wake_requested":live.display_wake_requested,
            "at_ms":std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?.as_millis() as u64,
        });
        if self.lab { row["lab"] = true.into(); }
        for key in [
            "path",
            "frames",
            "decoded_frames",
            "verified_video_frames",
            "damaged_video_frames",
            "video_damage_reason",
            "audio_buffers",
            "non_silent_audio_buffers",
            "width",
            "height",
            "source_width",
            "source_height",
            "capture_fps",
            "fps",
            "encoder",
            "encode_ms",
            "qsv_low_latency",
            "decoder",
            "decode_ms",
            "present_gap_p95_ms",
            "present_gap_max_ms",
            "rtt_ms",
            "video_jitter_ms",
            "video_kbps",
            "video_loss_pct",
            "playout_buffer_ms",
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
        self.monitor_info_with(None)
    }
    fn monitor_info_with(&mut self, known: Option<Vec<desk_windows::Monitor>>) -> Result<()> {
        if self.lab {
            let session = self.live.as_mut().context("没有会话")?;
            let (id, rate) = lab_display(&session.selected);
            session.selected = id.into();
            let screens = LAB_SCREENS.map(|(id, hz)| json!({"id":id,"name":format!("测试屏 {hz} Hz"),"width":1920,"height":1080,"primary":id == LAB_SCREENS[0].0}));
            if session.display_epoch != 0 { self.worker(json!({"type":"display_rate","max_fps":rate}))?; }
            return self.data(json!({"op":"screens","list":screens,"selected":id,"display_max_fps":rate,"modes":[],"privacy":false}));
        }
        let all = match known { Some(current) => current, None => monitors()? };
        let session = self.live.as_mut().context("没有会话")?;
        let selected = session.selected.clone();
        // The capture target is known. Some drivers cannot enumerate its optional desktop modes.
        let available = if session.switch_request.is_some() { session.display_modes.for_switch(&selected) } else { modes(&selected) };
        let display = all.iter().find(|m| m.id == selected).context("所采集的显示输出已断开")?;
        let max_fps = desk_stream_settings::nominal_hz(display.current_hz).min(desk_stream_settings::MAX_FPS);
        self.worker(json!({"type":"display_rate","max_fps":max_fps}))?;
        self.data(json!({"op":"screens","list":all,"selected":selected,"display_max_fps":max_fps,"modes":available.as_deref().unwrap_or_default(),"privacy":self.guard.privacy_active()}))?;
        if let Err(error) = available {
            self.data(json!({"op":"notice","message":format!("无法列出桌面分辨率：{error}")}))?;
        }
        Ok(())
    }
    pub(super) fn arm_privacy_output(&mut self) -> Result<()> {
        let v = monitors()?.into_iter().find(|m| m.virtual_display)
            .context("内置防窥屏未就绪，请在被控机设置中检测防窥驱动")?;
        if !self.guard.privacy_active() {
            self.guard.privacy(&v.id)?;
        }
        self.guard.verify_privacy()?;
        if let Some(s) = self.live.as_mut() {
            s.selected = v.id;
            s.frame_ack = false;
        }
        Ok(())
    }
    pub fn configure_privacy(&mut self, enabled: bool) -> Result<()> {
        ensure!(!self.lab, "单机测试配置禁止修改现场显示拓扑");
        if self.live.as_ref().is_some_and(|s| s.worker.is_some()) {
            self.input.release_all()?;
        }
        if enabled {
            self.arm_privacy_output()?;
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
        self.switch_to_display(device, None, None)
    }
    fn switch_to_display(&mut self, device: String, request: Option<String>, known: Option<Vec<desk_windows::Monitor>>) -> Result<()> {
        if !self.lab {
            self.input.release_all()?;
        } else {
            self.view.lab_pointer = None;
        }
        let session = self.live.as_mut().context("没有会话")?;
        session.selected = device.clone();
        session.switch_request = request;
        session.frame_ack = false;
        self.view.control_ready = false;
        if !session.peer_can_confirm_display {
            // Earlier viewers can only confirm the first picture of a fresh media stream.
            self.end(SessionStop::Interrupted, "正在切换显示输出并重新校验画面");
            return Ok(());
        }
        session.display_epoch = session.display_epoch.checked_add(1).context("显示切换序号溢出")?;
        let epoch = session.display_epoch;
        session.challenge = None;
        self.record_phase("local", "monitor_switch");
        self.worker(json!({"type":"monitor","device":if self.lab { None } else { Some(&device) },"epoch":epoch}))?;
        self.request_frame_ack()?;
        self.monitor_info_with(known)
    }
    fn request_frame_ack(&mut self) -> Result<()> {
        let nonce = uuid::Uuid::new_v4().to_string();
        let session = self.live.as_ref().context("没有会话")?;
        let epoch = session.display_epoch;
        self.data(json!({"op":"frame_check","nonce":nonce,"epoch":(epoch != 0).then_some(epoch),
            "switch_request":session.switch_request,"screen":session.selected,
            "host_switch":epoch != 0 && session.switch_request.is_none()}))?;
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
        ensure!(!self.s.prelogin || (host && self.current_desktop().native_console()), "Windows 登录会话已切换");
        ensure!(!host || !self.view.viewer_only, "该端点只允许作为主控");
        // The SYSTEM boot role stays paused even if logon completes between the
        // preceding session check and worker creation.
        let paused = host && (self.s.prelogin || (!self.lab && !desk_windows::interactive_desktop()));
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
                    || paused || session.selected.is_empty()
                    || monitors()?.iter().any(|m| m.id == session.selected),
                "上次选择的显示输出已断开"
            );
        }
        if host && !self.lab {
            ensure!(
                paused || !self.s.privacy
                    || self.guard.privacy_active()
                    || desk_windows::has_privacy_display()?,
                "无法开启防窥，请在被控机检查签名虚拟显示器"
            );
            if !self.s.prelogin { self.guard.begin_session()?; }
            self.record_phase("local", "guard_armed");
            self.live.as_mut().unwrap().armed = true;
            if self.s.privacy && !paused {
                self.configure_privacy(true)?;
            }
            self.wake_host_display(self.current_desktop());
        }
        let mon = if host && !self.lab && !paused {
            let monitor = self.chosen_monitor()?;
            self.record_phase("local", "monitor_selected");
            Some(monitor)
        } else {
            None
        };
        let profile = if self.s.relay || (host && self.s.force_software) {
            "low"
        } else {
            "balanced"
        };
        let mut cfg = json!({"type":"init","profile":profile,"desktop_paused":paused,"force_software":self.s.force_software,"ice_servers":ice,
            "relay_only":self.s.relay,"hwnd":if host{0}else{self.hwnd},"headless":self.lab && self.hwnd==0 && !host,"test_source":self.lab && host});
        if host && self.lab {
            let selected = &self.live.as_ref().context("没有会话")?.selected;
            cfg["display_max_fps"] = json!(lab_display(selected).1);
        }
        if let Some(m) = mon {
            // Use the active mode for the first frame; enumerate all modes when the control channel opens.
            cfg["display_max_fps"] = json!(desk_stream_settings::nominal_hz(m.current_hz).min(desk_stream_settings::MAX_FPS));
            cfg["device"] = json!(m.id);
            self.live.as_mut().unwrap().selected = m.id;
        }
        let prepared = match self.prepared.take().and_then(PreparedWorker::into_running) {
            Some(worker) => {
                self.record_phase("local", "worker_prepared");
                worker
            }
            _ => PreparedWorker::spawn(None)?,
        };
        let worker = Worker::start(prepared, host, cfg)?;
        self.record_phase("local", "worker_started");
        let live = self.live.as_mut().unwrap();
        for msg in live.pending_signals.drain(..) {
            worker.send(msg)?;
        }
        live.worker = Some(worker);
        live.desktop_paused = paused;
        if host {
            live.begin_negotiation(started, self.s.privacy || self.guard.privacy_active());
        }
        live.relay_reduced = self.s.relay;
        self.view.muted = false;
        self.view.quality = profile.into();
        self.view.rendered = 0;
        self.view.stats = Value::Null;
        self.last_clip = None;
        self.clipboard_revision = None;
        Ok(())
    }
    pub fn media_event(&mut self, v: Value) -> Result<()> {
        let Some(live) = &self.live else {
            return Ok(());
        };
        let id = live.id.clone();
        let host = live.host;
        match v["type"].as_str().unwrap_or("") {
            "cursor_feedback_enabled" if host => {
                self.live.as_mut().unwrap().cursor_feedback_enabled = true;
            }
            "presented_cursor" if !host => {
                self.view.cursor_shape = if live.channel && self.view.control_ready && !self.view.secure {
                    serde_json::from_value(v["shape"].clone())?
                } else { None };
            }
            "ready" => self.record_phase("local", "media_ready"),
            "desktop_suspended" if host => {
                self.live.as_mut().unwrap().desktop_paused = true;
                if self.live.as_ref().is_some_and(|session| session.channel) {
                    let state = self.current_desktop();
                    if state == DesktopState::Interactive || self.view.desktop_state != Some(state) {
                        self.host_desktop_changed(state)?;
                    }
                }
            }
            "first_frame" if !host => self.record_phase("local", "first_frame"),
            "frame_presented" if !host && live.channel && !live.ack_sent && !self.view.secure => {
                if live.challenge.as_deref().is_some_and(|nonce| Some(nonce) == v["nonce"].as_str()) {
                    self.data(json!({"op":"frame_ready","nonce":v["nonce"],"display_epoch_v1":true}))?;
                    self.live.as_mut().unwrap().ack_sent = true;
                    if !self.view.secure {
                        if let (Some(w), Some(h)) = (v["width"].as_u64(), v["height"].as_u64())
                            && w > 0 && h > 0 {
                            self.view.width = w as u32;
                            self.view.height = h as u32;
                        }
                        self.view.waiting_unlock_frame = false;
                        self.view.login_transition = None;
                        if let Some(screen) = self.view.switching_to.take() {
                            self.view.screen = screen;
                            // Input and frame_ready share the same ordered control stream.
                            self.view.input_on_present = true;
                        }
                    }
                    self.redial = None;
                }
            }
            "sdp"=>self.signal(json!({"type":"signal","session_id":id,"data":{"type":v["kind"],"sdp":v["sdp"]}}))?,
            "ice"=>self.signal(json!({"type":"signal","session_id":id,"data":{"type":"candidate","candidate":{"candidate":v["candidate"],"sdpMLineIndex":v["mline"]}}}))?,
            "channel" => {
                let open = v["open"].as_bool().unwrap_or(false);
                if open != live.channel {
                    self.record_phase("local", if open { "channel_open" } else { "channel_closed" });
                }
                self.channel_changed(open);
            },
            "state"=>{self.view.status=format!("媒体连接 · {}",v["state"].as_str().unwrap_or(""));if matches!(v["state"].as_str(),Some("failed"|"disconnected")){self.end(SessionStop::Interrupted, "媒体连接中断，正在等待重连");}}
            "stats"=>{
                let channel_open = live.channel;
                if host && channel_open && !self.lab && !self.view.secure
                    && v["source_width"].as_u64().is_some() && self.view.stats["source_width"].as_u64().is_some()
                    && (v["source_width"] != self.view.stats["source_width"] || v["source_height"] != self.view.stats["source_height"]) {
                    self.monitor_info()?;
                }
                self.view.stats=v.clone();
                if host && channel_open && v["encoder"].is_string() {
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
                    let low_only = v["path"]=="relay" || self.view.host_video.as_ref().is_some_and(|c| c.compatibility);
                    if session.channel && let Some(q)=session.adaptive.sample(v["packets_received"].as_u64().unwrap_or(0),v["packets_lost"].as_i64().unwrap_or(0).max(0) as u64,v["rtt_ms"].as_f64(),low_only){
                        self.data(json!({"op":"quality","profile":q.name()}))?;
                    }
                    self.view.rendered=v["frames"].as_u64().unwrap_or(0);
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
                let result = self.inbound(payload);
                if host && payload["op"] == "key" && (result.is_err() || payload["down"] == true) {
                    let session = self.live.as_mut().unwrap();
                    // Send one status change per rejection/recovery, even during key repeat.
                    if result.is_err() != session.keyboard_rejected {
                        session.keyboard_rejected = result.is_err();
                        let message = match &result {
                            Err(error) => format!("被控机未能输入按键：{error}"),
                            Ok(()) => "被控机键盘输入已恢复".into(),
                        };
                        let _ = self.data(json!({"op":"notice","message":message}));
                    }
                }
                if let Err(error)=result {
                    // A release can be rejected before it reaches InputState (for example,
                    // during a desktop transition). Retry only presses this host still owns.
                    if host && (payload["op"] == "release" || (
                        matches!(payload["op"].as_str(), Some("button" | "key"))
                            && payload["down"].as_bool() == Some(false)
                    )) {
                        self.input.defer_release_all();
                    }
                    if host && matches!(payload["op"].as_str(),Some("monitor"|"mode"|"privacy"|"quality"|"video_limits"|"session_end_lock")) {
                        let _=self.data(json!({"op":"notice","message":error.to_string()}));
                    }
                    if host && payload["op"] == "monitor" && !self.view.secure
                        && let Some(request) = payload["switch_request"].as_str().filter(|id| !id.is_empty() && id.len() <= 128)
                        && let Some(session) = self.live.as_mut().filter(|s| s.channel) {
                        // Restore the actual target after hotplug or a rejected switch.
                        session.switch_request = Some(request.to_owned());
                        self.request_frame_ack()?;
                    }
                    return Err(error);
                }
            }
            "worker_exit" => {
                self.record_phase("local", "media_worker_exit");
                self.end(SessionStop::Interrupted, &format!("媒体进程已退出 {}", v["message"]));
            }
            "startup_blocked" => {
                self.record_phase("local", "media_start_blocked");
                self.end(SessionStop::Forced, v["message"].as_str().unwrap_or("Windows 网络策略尚未配置，连接已取消"));
            }
            "error" => {
                self.record_phase("local", "media_worker_error");
                self.view.status = format!("媒体：{}", v["message"].as_str().unwrap_or("错误"));
            }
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
            self.end(SessionStop::Interrupted, "控制通道已断开，正在等待重连");
            return;
        }
        live.channel = true;
        self.view.status = "远程桌面已连接".into();
        if live.host
            && !self.end_expired_handshake()
            && let Err(error) = self.open_host_channel()
        {
            self.end(SessionStop::Forced, &format!("无法确认被控桌面：{error:#}"));
        }
    }
    fn open_host_channel(&mut self) -> Result<()> {
        self.host_desktop_changed(self.current_desktop())
    }
    pub(super) fn can_exchange_desktop_data(&self) -> bool {
        !self.view.secure
            && self.live.as_ref().is_some_and(|s| s.channel && s.desktop_confirmed)
            && self.current_desktop() == DesktopState::Interactive
    }
    fn reset_clipboard_baseline(&mut self) {
        self.last_clip = self.lab.then(|| self.lab_clip.clone());
        // Reading the sequence does not need an open clipboard or copy any text.
        self.clipboard_revision = if self.lab {
            None
        } else {
            desk_windows::clipboard_revision()
        };
    }
    fn confirm_interactive_desktop(&mut self) {
        let session = self.live.as_mut().expect("confirmed frame belongs to the active session");
        if !session.desktop_confirmed {
            session.desktop_confirmed = true;
            // Snapshot here so text copied while waiting for Windows is not replayed on unlock.
            self.reset_clipboard_baseline();
        }
    }
    fn poll_clipboard(&mut self) {
        let (revision, text) = if self.lab {
            (None, self.lab_clip.clone())
        } else {
            let Some(revision) = desk_windows::clipboard_revision() else {
                self.clipboard_revision = None;
                return;
            };
            let Some(last) = self.clipboard_revision else {
                self.clipboard_revision = Some(revision);
                return;
            };
            if last == revision {
                return;
            }
            let Ok(text) = desk_windows::clipboard_get() else {
                // Another application can hold the clipboard. Retry this change on the next tick.
                return;
            };
            (Some(revision), text)
        };
        if text.len() <= 48 * 1024 && self.last_clip.as_ref() != Some(&text) {
            if self.data(json!({"op":"clip","text":text})).is_err() {
                return;
            }
            self.last_clip = Some(text);
        }
        self.clipboard_revision = revision;
    }
    pub(super) fn queue_files(&mut self, paths: Vec<std::path::PathBuf>) -> Result<()> {
        ensure!(self.can_exchange_desktop_data(), "当前桌面不能传输文件");
        if let Some(msg) = self.files.enqueue(paths)? {
            self.send_file_record(msg)?;
        }
        Ok(())
    }

    fn send_file_record(&mut self, msg: Wire) -> Result<()> {
        let id = msg.id();
        if let Err(e) = self.data(json!({"op":"file","message":msg})) {
            self.files.cancel(id);
            return Err(e);
        }
        Ok(())
    }
    pub(super) fn set_video_limits(&mut self, update: impl FnOnce(&mut desk_stream_settings::VideoLimits)) -> Result<()> {
        let live = self.live.as_ref().context("没有会话")?;
        ensure!(!live.host && self.view.control_ready && !self.view.secure && self.view.supports_video_limits, "被控端尚未就绪或不支持独立串流上限");
        let peer = live.peer.clone();
        let mut limits = self.s.device_limits.get(&peer).copied().unwrap_or_default();
        update(&mut limits);
        limits.validate().map_err(anyhow::Error::msg)?;
        self.data(json!({"op":"video_limits","limits":self.view.limits_for_display(limits)}))?;
        if limits == Default::default() { self.s.device_limits.remove(&peer); }
        else { self.s.device_limits.insert(peer, limits); }
        self.s.save(&self.dir)
    }
    fn inbound(&mut self, p: &Value) -> Result<()> {
        let live = self.live.as_ref().context("没有会话")?;
        let host = live.host;
        let op = field(p, "op")?;
        if op.starts_with("lock_") { return self.lock_message(op, p); }
        if op == "capture_state" && !host {
            let capture = HostVideo::read(p)?;
            if capture.compatibility {
                self.view.quality = "low".into();
            }
            self.view.host_video = Some(capture);
            return Ok(());
        }
        if op == "frame_ready" && host {
            if self.view.secure || self.current_desktop() != DesktopState::Interactive { return Ok(()); }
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
            let session = self.live.as_mut().unwrap();
            session.frame_ack = true;
            session.peer_can_confirm_display = p["display_epoch_v1"] == true;
            self.view.control_ready = true;
            self.live.as_mut().unwrap().ready_deadline = None;
            if self.grace.is_some() {
                self.guard.reconnected();
                self.grace = None;
            }
            self.data(json!({"op":"control_ready","nonce":p["nonce"],
                "lock_on_session_end": self.s.lock_on_session_end}))?;
            self.confirm_interactive_desktop();
            return Ok(());
        }
        if op == "frame_check" && !host {
            if self.view.secure { return Ok(()); }
            if let Some(request) = live.switch_request.as_deref()
                && p["switch_request"].as_str() != Some(request) {
                if p["host_switch"] != true { return Ok(()); }
                // The host changed its output locally, e.g. for display privacy.
                self.live.as_mut().unwrap().switch_request = None;
                self.view.switching_to = None;
            }
            self.view.control_ready = false;
            self.view.input_on_present = false;
            if self.view.switching_to.is_some() && let Some(screen) = p["screen"].as_str() {
                self.view.switching_to = Some(screen.to_owned());
            }
            let nonce = field(p, "nonce")?;
            ensure!(!nonce.is_empty() && nonce.len() <= 128, "无效的画面确认请求");
            self.worker(json!({"type":"watch_frame","nonce":nonce,"epoch":p["epoch"]}))?;
            let session = self.live.as_mut().unwrap();
            session.challenge = Some(nonce.to_owned());
            session.ack_sent = false;
            return Ok(());
        }
        if op == "control_ready" && !host {
            // A late response to an earlier frame check cannot grant or revoke control.
            if self.view.secure || !live.ack_sent
                || live.challenge.as_deref().is_none_or(|expected| {
                    p["nonce"].as_str() != Some(expected)
                })
            {
                return Ok(());
            }
            self.view.remote_lock_on_session_end = p["lock_on_session_end"].as_bool();
            // Only a confirmed, usable desktop counts as a recent connection.
            if !self.view.control_ready {
                self.view.control_ready = true;
                self.view.input_on_present = false;
                self.view.waiting_unlock_frame = false;
                self.view.login_transition = None;
                if self.view.status == WAITING_FOR_CONTROL {
                    self.view.status = "远程桌面已连接，可操作".into();
                }
                let peer = live.peer.clone();
                self.record_phase("local", "control_ready");
                if self.s.last_controlled.as_ref() != Some(&peer) {
                    self.s.last_controlled = Some(peer.clone());
                    self.s.save(&self.dir)?;
                }
                // Restore the user's ceiling, never a transient congestion downgrade.
                if let Some(&quality) = self.s.device_quality.get(&peer) {
                    self.live.as_mut().unwrap().adaptive.prefer(quality);
                    self.data(json!({"op":"quality","profile":quality.name()}))?;
                }
                if self.view.supports_video_limits && !self.view.secure {
                    let preference = self.s.device_limits.get(&peer).copied().unwrap_or_default();
                    self.data(json!({"op":"video_limits","limits":self.view.limits_for_display(preference)}))?;
                }
            }
            self.live.as_mut().unwrap().switch_request = None;
            self.confirm_interactive_desktop();
            return Ok(());
        }
        if op == "screen_modes" && !host {
            if p["selected"].as_str() == Some(&self.view.screen) {
                self.view.modes = p["modes"].as_array().cloned().unwrap_or_default();
            }
            return Ok(());
        }
        if op == "screens" && !host {
            let previous = self.view.maximum_frame_rate();
            self.view.screens = p["list"].as_array().cloned().unwrap_or_default();
            self.view.modes = p["modes"].as_array().cloned().unwrap_or_default();
            self.view.screen = field(p, "selected")?.into();
            self.view.display_max_fps = p["display_max_fps"].as_u64().and_then(|hz| u32::try_from(hz).ok()).filter(|&hz| hz > 0).map(|hz| hz.min(desk_stream_settings::MAX_FPS));
            self.view.privacy_active = p["privacy"].as_bool().unwrap_or(false);
            if self.view.control_ready && self.view.supports_video_limits && !self.view.secure && previous != self.view.maximum_frame_rate() {
                let preference = self.s.device_limits.get(&live.peer).copied().unwrap_or_default();
                self.data(json!({"op":"video_limits","limits":self.view.limits_for_display(preference)}))?;
            }
            return Ok(());
        }
        if op == "login_handoff" && !host && self.view.secure {
            self.live.as_mut().unwrap().login_handoff = true;
            self.view.control_ready = false;
            self.view.status = "Windows 正在登录，等待原桌面接管…".into();
            self.record_phase("received", "login_handoff");
            return self.data(json!({"op":"login_handoff_ack"}));
        }
        if op == "login_handoff_ack" && host && self.s.prelogin {
            if let Some(live) = self.live.as_mut() {
                if live.handoff_deadline.is_some() { live.login_handoff = true; }
            }
            return Ok(());
        }
        if op == "desktop" && !host {
            let previous_lock = self.view.lock_epoch;
            self.live.as_mut().unwrap().display_wake_requested = p["display_wake_requested"].as_bool();
            self.viewer_desktop_changed(p)?;
            self.view.supports_fast_switch = p["display_switch_v2"] == true;
            if let Some(supported) = p["video_limits"].as_bool() {
                self.view.supports_video_limits = supported;
                self.view.max_video_kbps = p["max_video_kbps"].as_u64()
                    .and_then(|limit| u32::try_from(limit).ok())
                    .filter(|&limit| limit >= 1_000);
            }
            self.view.secure = p["secure"].as_bool().unwrap_or(true);
            if self.view.secure {
                self.view.cursor_shape = None;
                self.cancel_transfers();
                self.last_clip = None;
                self.clipboard_revision = None;
                if self.hwnd != 0 && let Some(epoch) = self.view.lock_epoch
                    && Some(epoch) != previous_lock && let Err(error) = self.open_lock_view(epoch) {
                    self.view.lock_message = format!("无法打开 Windows 登录页：{error}");
                }
            } else if self.view.status == INPUT_PAUSED {
                self.view.status = if self.view.control_ready {
                    "远程桌面已连接，可操作"
                } else {
                    WAITING_FOR_CONTROL
                }.into();
            }
            return Ok(());
        }
        if op == "notice" {
            self.view.status = field(p, "message")?.to_string();
            return Ok(());
        }
        if op == "file" && p["message"]["op"] == "cancel" {
            let id = serde_json::from_value(p["message"]["id"].clone())?;
            self.next_ack.retain(|(_, w)| w.id() != id);
            self.files.handle(Wire::Cancel { id })?;
            return Ok(());
        }
        if matches!(op, "file" | "clip") {
            ensure!(self.can_exchange_desktop_data(), "桌面尚未就绪，已暂停文件和剪贴板传输");
        } else if host && matches!(op, "point" | "button" | "wheel" | "key" | "release") {
            // InputState validates the live Windows desktop immediately before
            // each SendInput. Avoid a second synchronous WTS query per mouse move.
            ensure!(!self.view.secure, INPUT_PAUSED);
        } else {
            ensure!(self.lab || desk_windows::interactive_desktop(), "当前 Windows 桌面已暂停远程输入和办公数据");
        }
        if host && self.guard.privacy_active() {
            self.guard.verify_privacy()?;
            ensure!(live.frame_ack, "等待防窥画面确认");
        }
        match op {
            "file" => {
                let msg: Wire = serde_json::from_value(p["message"].clone())?;
                let id = msg.id();
                match self.files.handle(msg) {
                    Ok(Some(w)) => {
                        if matches!(w, Wire::Ack { .. } | Wire::Chunk { .. })
                            && self.view.stats["path"] == "relay"
                        {
                            // Pace one chunk every 180 ms (~0.55 Mbit/s), leaving the relay to media.
                            self.next_ack
                                .push_back((Instant::now() + Duration::from_millis(180), w));
                        } else {
                            self.send_file_record(w)?;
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
                let s = field(p, "text")?;
                ensure!(s.len() <= 48 * 1024, "文本过长");
                if Some(s) != self.last_clip.as_deref() {
                    if self.lab {
                        self.lab_clip = s.into();
                    } else {
                        desk_windows::clipboard_set(s)?;
                    }
                    self.last_clip = Some(s.into());
                }
            }
            "video_limits" if host => {
                ensure!(live.frame_ack && !self.view.secure, "等待远端桌面就绪");
                let limits: desk_stream_settings::VideoLimits = serde_json::from_value(p["limits"].clone())?;
                limits.validate().map_err(anyhow::Error::msg)?;
                self.worker(json!({"type":"video_limits","limits":limits}))?;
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
                let request = p["switch_request"].as_str().filter(|id| !id.is_empty() && id.len() <= 128).map(str::to_owned);
                let known = if self.lab { None } else { Some(monitors()?) };
                let available = if let Some(all) = &known {
                    all.iter().any(|m| m.id == device && (!self.guard.privacy_active() || m.virtual_display))
                } else {
                    LAB_SCREENS.iter().any(|(id, _)| *id == device)
                };
                if !available || !live.peer_can_confirm_display {
                    self.data(json!({"op":"notice","message":if available { "此版本不支持会话内切屏，请更新主控端" } else { "所选显示器已断开或不可用" }}))?;
                    if request.is_some() {
                        self.live.as_mut().unwrap().switch_request = request;
                        self.request_frame_ack()?;
                        self.monitor_info_with(known)?;
                    }
                    return Ok(());
                }
                self.switch_to_display(device.into(), request, known)?;
            }
            "mode" if host => {
                ensure!(!self.lab, "测试配置已隔离显示更改");
                let sel = self.live.as_ref().unwrap().selected.clone();
                let mode: Mode = serde_json::from_value(p["mode"].clone())?;
                self.guard.set_mode(&sel, mode)?;
                self.live.as_mut().unwrap().display_modes = Default::default();
                self.monitor_info()?;
            }
            "session_end_lock" if host => {
                ensure!(self.s.allow && live.channel && live.frame_ack && !self.view.secure, "等待被控电脑确认可操作画面");
                let enabled = p["enabled"].as_bool().context("缺少退出锁屏设置")?;
                if self.s.lock_on_session_end != enabled {
                    let mut settings = self.s.clone();
                    settings.lock_on_session_end = enabled;
                    settings.save(&self.dir)?;
                    self.s = settings;
                }
                self.data(json!({"op":"session_end_lock","enabled":enabled}))?;
            }
            "session_end_lock" if !host => {
                ensure!(live.channel && self.view.remote_lock_on_session_end.is_some(), "被控端未声明退出锁屏设置");
                let enabled = p["enabled"].as_bool().context("被控端返回的退出锁屏设置无效")?;
                self.view.remote_lock_on_session_end = Some(enabled);
                if live.pending_end_lock == Some(enabled) {
                    self.live.as_mut().unwrap().pending_end_lock = None;
                }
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
                    if matches!(op, "point" | "button" | "release") {
                        self.view
                            .lab_pointer
                            .get_or_insert_default()
                            .observe(op, p);
                    }
                    self.view.status = format!("单机输入测试 · {op}");
                    if op == "point" { self.note_remote_pointer(); }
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
                    "point" => {
                        self.input.pointer(&screen, p["x"].as_f64().context("缺少 x")?, p["y"].as_f64().context("缺少 y")?)?;
                        self.note_remote_pointer();
                    }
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
    /// A short lease routes the cursor locally during a gesture and back into video when idle.
    fn note_remote_pointer(&mut self) {
        let Some(live) = self.live.as_mut() else { return };
        if live.cursor_feedback_enabled && live.last_pointer_notice.is_none_or(|last| last.elapsed() >= Duration::from_millis(100)) {
            live.last_pointer_notice = Some(Instant::now());
            let _ = self.worker(json!({"type":"cursor_motion"}));
        }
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
        self.record_phase("local", "negotiation_timeout");
        self.end(SessionStop::Forced, reason);
        true
    }
    /// Notifications and the polling fallback both read the actual physical desktop.
    pub(super) fn recheck_host_desktop(&mut self, saw_lock: bool) -> bool {
        if self.live.as_ref().is_some_and(|s| s.host && s.channel) {
            self.last_desktop_poll = Instant::now();
            let sampled = self.current_desktop();
            // A quick lock/unlock can finish between two samples. Revoke the old
            // frame and wait for a fresh OS query before resuming the same session.
            let state = if saw_lock && sampled == DesktopState::Interactive {
                DesktopState::ProtectedOrUnavailable
            } else {
                sampled
            };
            if self.view.desktop_state != Some(state) && let Err(error) = self.host_desktop_changed(state) {
                self.end(SessionStop::Interrupted, &format!("桌面切换失败，正在重新协商：{error}"));
                return false;
            }
        }
        true
    }
    pub fn timers(&mut self) {
        if self.s.prelogin && !self.boot_session_active() {
            if let Some(live) = self.live.as_mut().filter(|s| s.channel) {
                if live.handoff_deadline.is_none() {
                    live.handoff_deadline = Some(Instant::now() + Duration::from_secs(1));
                    live.console_host = None;
                    let _ = self.data(json!({"op":"login_handoff"}));
                    return;
                }
                if !live.login_handoff && live.handoff_deadline.is_some_and(|deadline| Instant::now() < deadline) {
                    return;
                }
            }
            self.end(SessionStop::Interrupted, "正在交接 Windows 用户桌面");
            self.quit = true;
            return;
        }
        if let Some(event) = &self.stop_event
            && desk_windows::service_stop_requested(event).unwrap_or(true)
        {
            self.end(if self.s.prelogin { SessionStop::Interrupted } else { SessionStop::Forced }, "服务已关闭");
            self.quit = true;
            return;
        }
        self.end_expired_handshake();
        if let Some((peer, until, next)) = self.redial.clone() {
            let now = Instant::now();
            if now >= until {
                self.redial = None;
                self.view.login_transition = None;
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
                self.end(SessionStop::Forced, "本机已取回控制");
            }
        }
        if self
            .next_ack
            .front()
            .is_some_and(|(t, _)| Instant::now() >= *t)
        {
            if !self.can_exchange_desktop_data() {
                self.cancel_transfers();
            } else if let Some((_, w)) = self.next_ack.pop_front() {
                let _ = self.data(json!({"op":"file","message":w}));
            }
        }
        if self.live.as_ref().is_some_and(|s| s.host && s.channel) {
            if self.last_desktop_poll.elapsed() >= Duration::from_millis(100) && !self.recheck_host_desktop(false) {
                return;
            }
            if let Some(live) = self.live.as_mut()
                && let Some(result) = live.display_modes.poll(&live.selected) {
                let message = match result {
                    Ok(modes) => json!({"op":"screen_modes","selected":live.selected,"modes":modes}),
                    Err(e) => json!({"op":"notice","message":format!("无法列出桌面分辨率：{e}")}),
                };
                let _ = self.data(message);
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
        if !host && s.lock_read_retry_at.is_some_and(|at| Instant::now() >= at)
            && let Some(epoch) = self.view.lock_epoch {
            self.live.as_mut().unwrap().lock_read_retry_at = None;
            if let Err(error) = self.open_lock_view(epoch) { self.view.lock_message = error.to_string(); }
        }
        if !self.can_exchange_desktop_data() {
            return;
        }
        self.poll_clipboard();
    }
}
