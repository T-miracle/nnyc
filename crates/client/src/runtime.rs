use crate::{
    network::{Api, Device, NetEvent, field},
    profile::{Settings, server_url},
    worker::{PreparedWorker, Worker},
};
use anyhow::{Context, Result, bail, ensure};
use desk_client::transfer::{Files, Wire};
use desk_stream_settings::VideoLimits;
use desk_windows::{DisplayGuard, InputState};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::sync::mpsc::{self, UnboundedReceiver, UnboundedSender};
use tokio::task::JoinHandle;

pub(super) const WAITING_FOR_CONTROL: &str = "等待被控机确认可操作画面";
pub(super) const INPUT_PAUSED: &str = "被控机已锁屏或进入安全桌面，键鼠输入已暂停";

#[derive(Debug, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum Command {
    Login {
        server: String,
        user: String,
        password: String,
        name: String,
    },
    Refresh,
    Logout,
    Allow {
        enabled: bool,
    },
    StartupStatus {
        enabled: bool,
    },
    CheckPrivacyDisplay,
    #[serde(skip)]
    CheckLockConsole,
    Privacy {
        enabled: bool,
    },
    Relay {
        enabled: bool,
    },
    SoftwareVideo {
        enabled: bool,
    },
    Revoke {
        id: String,
    },
    Connect {
        id: String,
    },
    /// Bind the native video target and dial as one operation on the engine thread.
    #[serde(skip)]
    OpenViewer { id: String, hwnd: usize, ticket: u64 },
    #[serde(skip)]
    CloseViewer { id: String, ticket: u64 },
    End,
    Hwnd {
        value: usize,
    },
    Remote {
        payload: Value,
    },
    #[serde(skip)]
    OpenLockConsole { epoch: uuid::Uuid },
    #[serde(skip)]
    LockPresented { epoch: uuid::Uuid, serial: u64 },
    #[serde(skip)]
    LockInput { epoch: uuid::Uuid, layout_id: Option<uuid::Uuid>, input: crate::lock_console::Input },
    SetFrameRate { fps: Option<u32> },
    SetBitrate { kbps: Option<u32> },
    SetConnectionOverlay { visible: bool },
    File {
        path: PathBuf,
    },
    QueueFiles { paths: Vec<PathBuf> },
    OpenInbox,
    CancelFiles,
    Mute {
        enabled: bool,
    },
    LabClipboard {
        text: String,
    },
    Quit,
}
#[derive(Clone, Serialize, PartialEq)]
pub struct HostVideo {
    pub capture_source: String,
    pub encoder: String,
    /// Effective QSV property reported by the host when the encoder exposes it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub qsv_low_latency: Option<bool>,
    pub compatibility: bool,
    pub video_limits: Option<AppliedLimits>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub startup_times: Option<StartupTimes>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pipeline: Option<HostPipeline>,
}

/// Numeric host milestones distinguish capture/encode/send stalls from local rendering.
#[derive(Clone, Serialize, Deserialize, PartialEq)]
pub struct HostPipeline {
    pub capture_ticks: u64,
    pub submitted_frames: u64,
    pub sent_frames: u64,
    pub encoder_restarts: u64,
    pub last_encoder_error: Option<i32>,
    /// Average milliseconds spent acquiring each desktop image in this interval.
    #[serde(default)]
    pub capture_ms: Option<f64>,
    /// Average encode submission/output time, including color conversion.
    #[serde(default)]
    pub encode_ms: Option<f64>,
    /// Average time spent enqueueing each access unit to WebRTC.
    #[serde(default)]
    pub publish_ms: Option<f64>,
    /// Capture ticks skipped because the bounded sender queue was full.
    #[serde(default)]
    pub backpressure_skips: u64,
    /// Last DXGI acquisition HRESULT; -1 denotes a local format/geometry rejection.
    #[serde(default)]
    pub capture_error: Option<i32>,
    /// True only when the codec imports GPU surfaces without CPU pixel readback.
    #[serde(default)]
    pub encoder_gpu_input: bool,
    /// Optional GPU probe failure (stage, API code); stages are documented by the media ABI.
    #[serde(default)]
    pub gpu_fallback: Option<(u8, i32)>,
    /// GPU readback payload for the last input; excludes driver-specific row padding.
    #[serde(default)]
    pub encoder_readback_bytes: u64,
    /// Failed GPU NV12 conversion HRESULT; the compatible BGRA path remains usable.
    #[serde(default)]
    pub conversion_error: Option<i32>,
    /// PCI vendor/device IDs of the actual capture texture, without a machine identifier.
    #[serde(default)]
    pub capture_adapter: Option<(u32, u32)>,
    /// Interval means from the native codec, absent on older hosts.
    #[serde(default)]
    pub encode_stages: Option<EncodeStages>,
}

/// Readback is included in preparation, so these four values must not be summed.
#[derive(Clone, Serialize, Deserialize, PartialEq)]
pub struct EncodeStages {
    pub prepare_ms: Option<f64>,
    pub readback_ms: Option<f64>,
    pub submit_ms: Option<f64>,
    pub receive_ms: Option<f64>,
}

/// Host-side elapsed times from ordinary desktop capture start, without pixels or input data.
#[derive(Clone, Serialize, Deserialize, PartialEq)]
pub struct StartupTimes {
    pub first_capture_ms: Option<u64>,
    pub first_encoded_ms: Option<u64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct AppliedLimits {
    pub fps: u32,
    pub kbps: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub encoder_kbps: Option<u32>,
    pub requested: VideoLimits,
}

impl HostVideo {
    pub fn read(v: &Value) -> Result<Self> {
        let plugin = |key| -> Result<String> {
            let name = field(v, key)?;
            ensure!(
                !name.is_empty()
                    && name.len() <= 64
                    && name
                        .bytes()
                        .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-')),
                "无效的媒体插件名"
            );
            Ok(name.into())
        };
        let encoder = plugin("encoder")?;
        let qsv_low_latency = v["qsv_low_latency"].as_bool().filter(|_| matches!(encoder.as_str(),"h264_qsv"|"qsvh264enc"));
        Ok(Self {
            capture_source: plugin("capture_source")?,
            encoder,
            qsv_low_latency,
            compatibility: v["compatibility"].as_bool().context("缺少编码档位")?,
            video_limits: serde_json::from_value(v["video_limits"].clone())?,
            startup_times: serde_json::from_value(v["startup_times"].clone()).ok(),
            pipeline: serde_json::from_value(v["pipeline"].clone()).ok(),
        })
    }
}

/// A frozen, noninteractive picture bound to the same device while Windows changes host processes.
#[derive(Clone, PartialEq)]
pub struct LoginTransition {
    pub peer: String,
    pub picture: Arc<crate::lock_console::Picture>,
}

#[derive(Clone, Default, Serialize, PartialEq)]
pub struct View {
    #[serde(skip)]
    pub ui_revision: u64,
    #[serde(skip)]
    pub viewer_ticket: u64,
    #[serde(skip)]
    pub viewer_target: Option<String>,
    pub viewer_only: bool,
    pub signed: bool,
    pub online: bool,
    pub allow: bool,
    pub privacy: bool,
    pub relay: bool,
    pub force_software: bool,
    pub last_controlled: Option<String>,
    pub supports_video_limits: bool,
    pub show_connection_overlay: bool,
    /// Maximum accepted by this host's wire protocol, advertised when the channel opens.
    pub max_video_kbps: Option<u32>,
    pub display_max_fps: Option<u32>,
    pub video_limits: VideoLimits,
    pub host_video: Option<HostVideo>,
    pub cursor_shape: Option<desk_stream_settings::CursorShape>,
    pub server: String,
    pub user: String,
    pub name: String,
    pub device: String,
    pub devices: Vec<Device>,
    pub session: String,
    pub peer: String,
    pub host: bool,
    pub channel: bool,
    pub control_ready: bool,
    #[serde(skip)]
    pub switching_to: Option<String>,
    #[serde(skip)]
    pub input_on_present: bool,
    #[serde(skip)]
    pub supports_fast_switch: bool,
    pub status: String,
    pub screens: Vec<Value>,
    pub screen: String,
    pub modes: Vec<Value>,
    pub stats: Value,
    pub width: u32,
    pub height: u32,
    pub transfer: String,
    pub file_progress: Vec<desk_client::transfer::FileProgress>,
    pub queued_files: Vec<String>,
    pub recent_files: Vec<String>,
    pub muted: bool,
    pub secure: bool,
    pub desktop_state: Option<desk_windows::DesktopState>,
    #[serde(skip)]
    pub lock_epoch: Option<uuid::Uuid>,
    #[serde(skip)]
    pub lock_picture: Option<Arc<crate::lock_console::Picture>>,
    #[serde(skip)]
    pub login_transition: Option<LoginTransition>,
    #[serde(skip)]
    pub waiting_unlock_frame: bool,
    pub lock_message: String,
    pub lock_opening: bool,
    #[serde(skip)]
    pub lock_visible: bool,
    pub privacy_active: bool,
    /// Last policy confirmed by this host. Older hosts do not advertise a setting.
    pub remote_lock_on_session_end: Option<bool>,
    pub quality: String,
    pub rendered: u64,
    pub shutdown: bool,
    pub activation: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lab_clipboard: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lab_pointer: Option<crate::session::LabPointer>,
}
impl View {
    /// Older hosts support up to 60 fps and only advertise their Windows display modes.
    pub fn maximum_frame_rate(&self) -> u32 {
        if let Some(rate) = self.display_max_fps {
            return rate;
        }
        let selected = self.screens.iter().find(|m| m["id"].as_str() == Some(&self.screen));
        let rate = selected.and_then(|m| self.modes.iter()
            .filter(|mode| mode["width"] == m["width"] && mode["height"] == m["height"])
            .filter_map(|mode| mode["hz"].as_u64().and_then(|hz| u32::try_from(hz).ok()))
            .max()).unwrap_or(60);
        desk_stream_settings::nominal_hz(rate).min(60)
    }

    pub fn maximum_bitrate_kbps(&self) -> u32 {
        // Earlier hosts accepted at most 38 Mbps and didn't advertise this field.
        self.max_video_kbps.unwrap_or(38_000).min(desk_stream_settings::MAX_KBPS)
    }

    pub(super) fn limits_for_display(&self, mut limits: VideoLimits) -> VideoLimits {
        limits.max_fps = Some(desk_stream_settings::selected_fps(limits.max_fps, self.maximum_frame_rate()));
        limits.max_kbps = Some(limits.bitrate_kbps().min(self.maximum_bitrate_kbps()));
        limits
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum SessionStop {
    Closed,
    Interrupted,
    Forced,
}

/// Aggregate lock-page updates across this connection, independently of the H.264 stream.
#[derive(Default)]
pub(super) struct LockFrameStats {
    pub full: u64,
    pub patches: u64,
    pub painted: u64,
    pub last_paint: Option<(uuid::Uuid, Option<uuid::Uuid>, u64)>,
}

pub struct Connection {
    pub id: String,
    pub peer: String,
    pub host: bool,
    pub worker: Option<Worker>,
    pub(super) startup_stage: &'static str,
    /// First non-position event seen when draining this host worker's queued moves.
    next_media: Option<Value>,
    pub channel: bool,
    pub frame_ack: bool,
    /// A confirmed interactive frame permits clipboard and files across ordinary monitor switches.
    /// A change to the Windows secure desktop invalidates this confirmation.
    pub(super) desktop_confirmed: bool,
    pub(super) desktop_paused: bool,
    pub(super) display_wake_requested: Option<bool>,
    pub(super) lock_read_retries: u8,
    pub(super) lock_frames: LockFrameStats,
    pub(super) console_host: Option<crate::lock_console::host::Host>,
    pub(super) lock_read_retry_at: Option<Instant>,
    pub(super) display_epoch: u64,
    pub(super) peer_can_confirm_display: bool,
    pub(super) switch_request: Option<String>,
    pub(super) display_modes: crate::session::DisplayModes,
    pub(super) pending_end_lock: Option<bool>,
    /// An authenticated boot host is handing this connection to the user's process.
    pub(super) login_handoff: bool,
    pub(super) handoff_deadline: Option<Instant>,
    /// Report transitions to and from rejected keyboard input to the controller.
    pub(super) keyboard_rejected: bool,
    pub(super) cursor_feedback_enabled: bool,
    pub(super) last_pointer_notice: Option<Instant>,
    pub ack_sent: bool,
    pub challenge: Option<String>,
    pub selected: String,
    pub pending_signals: Vec<Value>,
    pub armed: bool,
    pub relay_reduced: bool,
    pub ready_deadline: Option<Instant>,
    pub adaptive: desk_client::quality::AdaptiveQuality,
}
impl Connection {
    fn pending(id: String, peer: String, host: bool) -> Self {
        Self {
            id,
            peer,
            host,
            worker: None,
            startup_stage: "request",
            next_media: None,
            channel: false,
            frame_ack: false,
            desktop_confirmed: false,
            desktop_paused: false,
            display_wake_requested: None,
            lock_read_retries: 0,
            lock_frames: Default::default(),
            console_host: None,
            lock_read_retry_at: None,
            display_epoch: 0,
            peer_can_confirm_display: false,
            switch_request: None,
            display_modes: Default::default(),
            pending_end_lock: None,
            login_handoff: false,
            handoff_deadline: None,
            keyboard_rejected: false,
            cursor_feedback_enabled: false,
            last_pointer_notice: None,
            ack_sent: false,
            challenge: None,
            selected: String::new(),
            pending_signals: vec![],
            armed: false,
            relay_reduced: false,
            ready_deadline: None,
            adaptive: Default::default(),
        }
    }
}
pub(super) struct HostGrace {
    pub peer: String,
    pub prior_session: String,
    pub screen: String,
    pub until: Instant,
}

pub enum Report {
    Gui(std::fs::File),
    Console(std::fs::File),
}

/// Keep the outgoing transport alive until the server acknowledges End. Otherwise
/// ICE loss can arrive first and make a deliberate exit look like a reconnect timeout.
struct ClosingViewer {
    session: String,
    _worker: Worker,
    deadline: tokio::time::Instant,
}
impl ClosingViewer {
    fn acknowledged_by(&self, event: &NetEvent) -> bool {
        matches!(event, NetEvent::Offline(_)) || matches!(event, NetEvent::Received(v)
            if v["type"] == "ended" && v["session_id"] == self.session)
    }
}

pub struct Engine {
    pub report: Option<Report>,
    pub s: Settings,
    pub dir: PathBuf,
    pub view: View,
    pub live: Option<Connection>,
    closing_viewer: Option<ClosingViewer>,
    pub(super) prepared: Option<PreparedWorker>,
    retry_prepare: Option<Instant>,
    pub guard: DisplayGuard,
    pub files: Files,
    pub input: InputState,
    pub(super) last_clip: Option<String>,
    pub(super) clipboard_revision: Option<std::num::NonZeroU32>,
    pub lab: bool,
    pub hwnd: usize,
    api: Api,
    published: Arc<Mutex<View>>,
    net: UnboundedReceiver<NetEvent>,
    signal_task: Option<JoinHandle<()>>,
    signal_stop: Option<mpsc::Sender<()>>,
    pub wire: Option<UnboundedSender<Value>>,
    pub(super) grace: Option<HostGrace>,
    pub(super) stop_event: Option<String>,
    pub next_ack: std::collections::VecDeque<(Instant, Wire)>,
    last_poll: Instant,
    pub last_clip_poll: Instant,
    pub(super) last_desktop_poll: Instant,
    pub last_guard_error: String,
    pub lab_clip: String,
    pub requested: String,
    pub quit: bool,
    pub(super) redial: Option<(String, Instant, Instant)>,
    cancel_dial: bool,
}
async fn media_next(s: &mut Option<Connection>) -> Option<Value> {
    let Some(session) = s.as_mut() else {
        return std::future::pending().await;
    };
    let Some(worker) = session.worker.as_mut() else {
        return std::future::pending().await;
    };
    if let Some(event) = session.next_media.take() {
        return Some(event);
    }
    let mut event = worker.events.recv().await?;
    if session.host && is_pointer_position(&event) {
        // No timer: a lone move is ready immediately. Bounding the drain also
        // gives the runtime's signalling and session timers a turn during floods.
        for _ in 1..64 {
            let Ok(next) = worker.events.try_recv() else {
                break;
            };
            if !is_pointer_position(&next) {
                session.next_media = Some(next);
                break;
            }
            event = next;
        }
    }
    Some(event)
}

fn is_pointer_position(event: &Value) -> bool {
    let payload = &event["payload"];
    event["type"] == "data"
        && payload["op"] == "point"
        && ["x", "y"].into_iter().all(|axis| {
            payload[axis]
                .as_f64()
                .is_some_and(|value| (0.0..=1.0).contains(&value))
        })
}
impl Engine {
    pub fn new(
        dir: PathBuf,
        s: Settings,
        view: Arc<Mutex<View>>,
        lab: bool,
        stop_event: Option<String>,
    ) -> Result<Self> {
        let guard = DisplayGuard::new(dir.join("display-state.json"));
        let inbox = dir.join("Received");
        Files::clean_staging(&inbox)?;
        Ok(Self {
            report: None,
            s,
            dir,
            view: View {
                status: "等待登录".into(),
                ..Default::default()
            },
            live: None,
            closing_viewer: None,
            prepared: None,
            retry_prepare: None,
            guard,
            files: Files::new(inbox),
            input: InputState::default(),
            last_clip: None,
            clipboard_revision: None,
            lab,
            hwnd: 0,
            api: Api::new()?,
            published: view,
            net: mpsc::unbounded_channel().1,
            signal_task: None,
            signal_stop: None,
            wire: None,
            grace: None,
            stop_event,
            next_ack: Default::default(),
            last_poll: Instant::now(),
            last_clip_poll: Instant::now(),
            last_desktop_poll: Instant::now(),
            last_guard_error: String::new(),
            lab_clip: String::new(),
            requested: String::new(),
            quit: false,
            redial: None,
            cancel_dial: false,
        })
    }
    fn publish(&mut self) {
        self.view.signed = !self.s.token.is_empty();
        self.view.online = self.wire.is_some();
        self.view.privacy = self.s.privacy;
        self.view.allow = self.s.allow;
        self.view.relay = self.s.relay;
        self.view.force_software = self.s.force_software;
        self.view.show_connection_overlay = self.s.show_connection_overlay;
        self.view.last_controlled.clone_from(&self.s.last_controlled);
        self.view.video_limits = self.view.limits_for_display(self.live.as_ref().and_then(|s| self.s.device_limits.get(&s.peer)).copied().unwrap_or_default());
        self.view.name = self.s.name.clone();
        self.view.user = self.s.user.clone();
        self.view.device = self.s.device.clone();
        self.view.server = self.s.server.clone();
        self.view.session = self.live.as_ref().map(|s| s.id.clone()).unwrap_or_default();
        self.view.viewer_target = self.outbound_target().map(str::to_owned);
        if self.view.login_transition.as_ref().is_some_and(|held| self.view.viewer_target.as_ref() != Some(&held.peer)) {
            self.view.login_transition = None;
        }
        self.view.peer = self
            .live
            .as_ref()
            .map(|s| s.peer.clone())
            .unwrap_or_default();
        self.view.host = self.live.as_ref().is_some_and(|s| s.host);
        self.view.channel = self.live.as_ref().is_some_and(|s| s.channel);
        self.view.transfer = self.files.status.clone();
        self.view.file_progress = self.files.progress();
        self.view.queued_files = self.files.pending_names();
        self.view.recent_files = self.files.completed.iter().cloned().collect();
        if self.lab {
            self.view.lab_clipboard = Some(self.lab_clip.clone());
        }
        let mut published = self.published.lock().unwrap();
        if *published != self.view {
            self.view.ui_revision = self.view.ui_revision.wrapping_add(1);
            let changed_cursor = self.view.viewer_ticket != 0 && published.cursor_shape != self.view.cursor_shape;
            let changed_size = self.view.viewer_ticket != 0 && (published.width, published.height) != (self.view.width, self.view.height);
            published.clone_from(&self.view);
            drop(published);
            if changed_size && self.hwnd != 0 {
                crate::surface::notify_size(self.hwnd, self.view.width, self.view.height);
            }
            if changed_cursor && self.hwnd != 0 {
                crate::surface::notify_cursor(self.hwnd, self.view.cursor_shape);
            }
        }
    }
    /// Hold at most one idle runtime while online and expecting a session.
    fn prepare_media(&mut self) {
        let expected = self.view.viewer_only || self.s.allow || !self.requested.is_empty()
            || self.view.devices.iter().any(|d| d.online && d.kind != "client" && d.id != self.s.device)
            || self.live.as_ref().is_some_and(|s| !s.host);
        if self.wire.is_none() || self.quit || !expected {
            self.prepared = None;
            self.retry_prepare = None;
            return;
        }
        if self.prepared.is_some() || self.live.as_ref().is_some_and(|s| s.worker.is_some())
            || self.retry_prepare.is_some_and(|t| t > Instant::now()) {
            return;
        }
        // Failure here is only a missed optimization. A connection always attempts a fresh launch.
        let host = self.s.allow && !self.view.viewer_only && self.requested.is_empty()
            && self.live.as_ref().is_none_or(|s| s.host);
        match PreparedWorker::spawn((!self.s.force_software).then_some(host)) {
            Ok(worker) => self.prepared = Some(worker),
            Err(_) => self.retry_prepare = Some(Instant::now() + Duration::from_secs(30)),
        }
    }

    fn connect_signal(&mut self) {
        if let Some(task) = self.signal_task.take() {
            task.abort();
        }
        self.wire = None;
        let (push, rx) = mpsc::unbounded_channel();
        self.net = rx;
        let (stop, stopped) = mpsc::channel(1);
        self.signal_stop = Some(stop);
        let api = self.api.clone();
        let s = self.s.clone();
        let report_phases = self.report.is_some();
        self.signal_task = Some(tokio::spawn(async move {
            api.signal(s, push, stopped, report_phases).await;
        }));
    }
    pub fn signal(&self, v: Value) -> Result<()> {
        self.wire
            .as_ref()
            .context("信令未连接")?
            .send(v)
            .map_err(|_| anyhow::anyhow!("信令已断开"))
    }
    pub fn worker(&self, v: Value) -> Result<()> {
        self.live
            .as_ref()
            .and_then(|s| s.worker.as_ref())
            .context("媒体尚未启动")?
            .send(v)
    }
    pub fn data(&self, payload: Value) -> Result<()> {
        ensure!(
            self.live.as_ref().is_some_and(|s| s.channel),
            "数据通道尚未就绪"
        );
        let payload = match payload["op"].as_str() {
            Some("file") if payload["message"]["op"] == "cancel" => {
                // Cleanup is allowed while locked. Only the transfer ID goes on the wire.
                let id = serde_json::from_value(payload["message"]["id"].clone())?;
                json!({"op":"file","message":Wire::Cancel { id }})
            }
            Some("file" | "clip") => {
                ensure!(self.can_exchange_desktop_data(), "桌面尚未就绪，已暂停文件和剪贴板传输");
                payload
            }
            _ => payload,
        };
        self.worker(json!({"type":"data","payload":payload}))
    }
    fn finish_host(&mut self, stop: SessionStop, reason: &str) {
        if self.s.prelogin { return; }
        let lock = stop == SessionStop::Forced || self.s.lock_on_session_end;
        if !self.lab && let Err(error) = self.guard.finish(lock) {
            self.view.status = format!("{reason}；被控桌面恢复待重试：{error}");
        }
    }

    fn stop_session(&mut self, stop: SessionStop, reason: &str) {
        let loss = stop == SessionStop::Interrupted;
        let Some(c) = self.live.take() else { return };
        if loss && !c.host && c.login_handoff {
            if let Some(picture) = self.view.lock_picture.clone() {
                self.view.login_transition = Some(LoginTransition { peer: c.peer.clone(), picture });
            }
        } else if !loss {
            self.view.login_transition = None;
        }
        drop(c.console_host);
        self.clear_lock_view();
        self.view.desktop_state = None;
        let was_started = c.worker.is_some() || c.armed;
        self.view.status = reason.into();
        drop(c.worker);
        if !c.host && was_started && loss && !c.peer.is_empty() {
            if c.login_handoff && let Some((peer, deadline, _)) = self.redial.as_mut() {
                if *peer == c.peer { *deadline = (*deadline).max(Instant::now() + Duration::from_secs(120)); }
            }
            self.redial.get_or_insert((
                c.peer.clone(),
                Instant::now() + Duration::from_secs(if c.login_handoff { 120 } else { 15 }),
                Instant::now() + Duration::from_millis(550),
            ));
        }
        if c.host && was_started {
            let _ = self.input.release_all();
            if loss {
                let now = Instant::now();
                let until = self
                    .grace
                    .as_ref()
                    .map_or(now + Duration::from_secs(15), |g| g.until);
                if !self.lab {
                    self.guard
                        .disconnected(until.saturating_duration_since(now));
                }
                self.grace = Some(HostGrace {
                    peer: c.peer,
                    prior_session: c.id,
                    screen: c.selected,
                    until,
                });
            } else {
                self.grace = None;
                self.finish_host(stop, reason);
            }
        }
        self.files.cancel_all();
        self.files.completed.clear();
        self.files.status.clear();
        self.next_ack.clear();
        self.last_clip = None;
        self.clipboard_revision = None;
        self.requested.clear();
        self.view.display_max_fps = None;
        self.view.screens.clear();
        self.view.modes.clear();
        self.view.stats = Value::Null;
        self.view.host_video = None;
        self.view.cursor_shape = None;
        self.view.lab_pointer = None;
        self.view.supports_video_limits = false;
        self.view.max_video_kbps = None;
        self.view.rendered = 0;
        self.view.control_ready = false;
        self.view.switching_to = None;
        self.view.input_on_present = false;
        self.view.supports_fast_switch = false;
        self.view.secure = false;
        self.view.waiting_unlock_frame = false;
        self.view.privacy_active = false;
        self.view.remote_lock_on_session_end = None;
    }
    pub(super) fn end(&mut self, stop: SessionStop, reason: &str) {
        let interrupted = stop == SessionStop::Interrupted;
        if !interrupted {
            self.redial = None;
            if !self.requested.is_empty() {
                self.cancel_dial = true;
            }
        }
        if let Some(s) = &self.live {
            let op = if interrupted { "interrupt" } else { "end" };
            let sent = self.signal(json!({"type":op,"session_id":s.id})).is_ok();
            if sent && stop == SessionStop::Closed && !s.host {
                let session = s.id.clone();
                if let Some(worker) = self.live.as_mut().and_then(|s| s.worker.take()) {
                    let _ = worker.send(json!({"type":"mute","muted":true}));
                    self.closing_viewer = Some(ClosingViewer {
                        session,
                        _worker: worker,
                        deadline: tokio::time::Instant::now() + Duration::from_secs(2),
                    });
                }
            }
        }
        self.stop_session(stop, reason);
        if !interrupted && self.grace.take().is_some() {
            self.finish_host(stop, reason);
        }
    }
    /// End signalling travels separately from settings. Allow an in-flight host
    /// save to finish when the user toggles the switch and immediately closes.
    async fn close_from_ui(&mut self, reason: &str) {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        while self.live.as_ref().is_some_and(|s| !s.host && s.pending_end_lock.is_some()) {
            match tokio::time::timeout_at(deadline, media_next(&mut self.live)).await {
                Ok(Some(event)) => {
                    if self.media_event(event).is_err() { break; }
                }
                _ => break,
            }
        }
        self.end(SessionStop::Closed, reason);
    }
    async fn refresh(&mut self) -> Result<()> {
        if self.s.prelogin { self.last_poll = Instant::now(); return Ok(()); }
        self.view.devices = self.api.devices(&self.s).await?;
        self.last_poll = Instant::now();
        Ok(())
    }
    /// Keep the same video window through the automatic reconnect grace period.
    fn outbound_target(&self) -> Option<&str> {
        self.live.as_ref().filter(|s| !s.host).map(|s| s.peer.as_str())
            .or_else(|| (!self.requested.is_empty() && !self.cancel_dial).then_some(self.requested.as_str()))
            .or_else(|| self.redial.as_ref().map(|(peer, _, _)| peer.as_str()))
    }

    fn dial(&mut self, id: String) -> Result<()> {
        ensure!(!self.s.prelogin, "开机被控进程不能发起远程连接");
        ensure!(self.live.is_none() && self.requested.is_empty() && self.grace.is_none(), "已有会话");
        ensure!(id != self.s.device, "请选择另一台设备");
        self.signal(json!({"type":"connect","host_id":id}))?;
        self.redial = None;
        self.cancel_dial = false;
        self.requested = id;
        self.view.status = "等待被控机接受连接".into();
        Ok(())
    }

    async fn command(&mut self, c: Command) -> Result<()> {
        match c {
            Command::Login {
                server,
                user,
                password,
                name,
            } => {
                ensure!(self.live.is_none(), "请先结束会话");
                let server = server_url(&server)?;
                if self.lab {
                    ensure!(
                        url::Url::parse(&server)?
                            .host()
                            .is_some_and(|host| match host {
                                url::Host::Ipv4(ip) => ip.is_loopback(),
                                url::Host::Ipv6(ip) => ip.is_loopback(),
                                url::Host::Domain(d) => d == "localhost",
                            }),
                        "测试模式仅允许本机服务"
                    );
                }
                let mut s = if self.s.server == server && self.s.user == user {
                    self.s.clone()
                } else {
                    // The media transport is a preference for this Windows device.
                    Settings::default()
                };
                s.server = server;
                s.user = user;
                s.name = name;
                self.api.login(&mut s, password).await?;
                self.sync_enrollment(&s).await?;
                s.save(&self.dir)?;
                self.s = s;
                self.connect_signal();
                self.refresh().await?;
                self.view.status = "已登录".into();
            }
            Command::Refresh => self.refresh().await?,
            Command::Logout => {
                let mut disabled = self.s.clone();
                disabled.allow = false;
                self.sync_enrollment(&disabled).await?;
                self.end(SessionStop::Forced, "已退出");
                let revoked = self.api.logout(&self.s).await;
                if let Some(t) = self.signal_task.take() {
                    t.abort();
                }
                self.wire = None;
                self.net = mpsc::unbounded_channel().1;
                self.s.token.clear();
                self.s.allow = false;
                self.s.save(&self.dir)?;
                self.view.devices.clear();
                self.view.status = if revoked.is_ok() {
                    "已退出账号"
                } else {
                    "已在本机退出；请从另一设备核对服务端授权"
                }
                .into();
            }
            Command::Allow { enabled } => {
                ensure!(!self.view.viewer_only, "此窗口仅用于控制其他电脑");
                let mut changed = self.s.clone();
                changed.allow = enabled;
                self.sync_enrollment(&changed).await?;
                self.s.allow = enabled;
                if !enabled && (self.live.as_ref().is_some_and(|s| s.host) || self.grace.is_some())
                {
                    self.end(SessionStop::Forced, "本机已关闭远程控制");
                }
                self.s.save(&self.dir)?;
            }
            Command::StartupStatus { enabled } => {
                ensure!(!self.view.viewer_only, "此窗口仅用于控制其他电脑");
                ensure!(
                    self.live.is_none() && !self.lab,
                    "请在普通安装版的空闲会话中配置"
                );
                let s = self.s.clone();
                let dir = self.dir.clone();
                tokio::task::spawn_blocking(move || {
                    crate::boot_status::configure(&s, &dir, enabled)
                })
                .await??;
                self.view.status = if enabled {
                    "开机状态上报已配置，请确认安装时选中了 Windows 服务"
                } else {
                    "已关闭开机状态上报"
                }
                .into();
            }
            Command::CheckPrivacyDisplay => {
                self.view.status =
                    tokio::task::spawn_blocking(desk_windows::privacy_display_report).await??;
            }
            Command::CheckLockConsole => {
                ensure!(!self.lab && !self.view.viewer_only && self.live.is_none(), "请在被控机空闲时检查锁屏组件");
                self.view.status = tokio::task::spawn_blocking(|| -> Result<String> {
                    let _component = desk_windows::console::Client::connect()?;
                    Ok("内置 Windows 登录组件已就绪".into())
                }).await??;
            }
            Command::Privacy { enabled } => {
                ensure!(!self.view.viewer_only, "此窗口仅用于控制其他电脑");
                if enabled && !self.lab && !self.guard.privacy_active() {
                    ensure!(
                        desk_windows::has_privacy_display()?,
                        "内置防窥屏未就绪，请在设置中检测防窥驱动"
                    );
                }
                if self
                    .live
                    .as_ref()
                    .is_some_and(|s| s.host && s.worker.is_some())
                {
                    self.configure_privacy(enabled)?;
                }
                self.s.privacy = enabled;
                self.sync_enrollment(&self.s).await?;
                self.s.save(&self.dir)?;
            }
            Command::Relay { enabled } => {
                ensure!(self.live.is_none(), "请在连接前切换中继策略");
                self.s.relay = enabled;
                self.sync_enrollment(&self.s).await?;
                self.s.save(&self.dir)?;
            }
            Command::SoftwareVideo { enabled } => {
                ensure!(
                    self.live.is_none() && self.requested.is_empty(),
                    "请在连接前切换编解码方式"
                );
                self.s.force_software = enabled;
                self.sync_enrollment(&self.s).await?;
                self.s.save(&self.dir)?;
            }
            Command::Revoke { id } => {
                self.api.revoke(&self.s, &id).await?;
                self.s.device_quality.remove(&id);
                self.s.device_limits.remove(&id);
                if self.s.last_controlled.as_ref() == Some(&id) {
                    self.s.last_controlled = None;
                }
                self.s.save(&self.dir)?;
                self.refresh().await?;
            }
            Command::Connect { id } => self.dial(id)?,
            Command::OpenViewer { id, hwnd, ticket } => {
                self.view.viewer_ticket = ticket;
                self.dial(id)?;
                self.hwnd = hwnd;
            }
            Command::CloseViewer { id, ticket } if self.view.viewer_ticket == ticket => {
                self.hwnd = 0;
                if self.outbound_target() == Some(id.as_str()) {
                    self.close_from_ui("会话已结束").await;
                }
            }
            Command::CloseViewer { .. } => {}
            Command::End => self.close_from_ui("会话已结束").await,
            Command::SetFrameRate { fps } => {
                anyhow::ensure!(fps.is_none_or(|f| desk_stream_settings::FRAME_RATES.contains(&f) && f <= self.view.maximum_frame_rate()), "所选帧率超出被控显示器可用档位");
                self.set_video_limits(|limits| limits.max_fps = fps)?;
            }
            Command::SetConnectionOverlay { visible } => {
                if self.s.show_connection_overlay != visible {
                    let mut settings = self.s.clone();
                    settings.show_connection_overlay = visible;
                    settings.save(&self.dir)?;
                    self.s = settings;
                }
            }
            Command::SetBitrate { kbps } => {
                let kbps = kbps.unwrap_or(desk_stream_settings::DEFAULT_KBPS);
                ensure!(kbps <= self.view.maximum_bitrate_kbps(), "所选码率超出被控端支持的范围");
                self.set_video_limits(|limits| limits.max_kbps = Some(kbps))?;
            }
            Command::Hwnd { value } => {
                let first_window = self.hwnd == 0 && value != 0;
                self.hwnd = value;
                if first_window && self.view.secure && let Some(epoch) = self.view.lock_epoch
                    && self.live.as_ref().is_some_and(|s| !s.host && s.channel)
                {
                    self.open_lock_view(epoch)?;
                }
            }
            Command::OpenLockConsole { epoch } => self.open_lock_view(epoch)?,
            Command::LockPresented { epoch, serial } => self.lock_presented(epoch, serial)?,
            Command::LockInput { epoch, layout_id, input } => self.send_lock_input(epoch, layout_id, input)?,
            Command::Remote { mut payload } => {
                ensure!(
                    self.live.as_ref().is_some_and(|s| !s.host),
                    "当前没有控制端会话"
                );
                ensure!(!payload["op"].as_str().is_some_and(|op| op.starts_with("lock_")), "请在会话窗口操作 Windows 登录页");
                if matches!(
                    payload["op"].as_str(),
                    Some("key" | "point" | "button" | "wheel")
                ) {
                    ensure!(!self.view.secure, INPUT_PAUSED);
                    ensure!(self.view.control_ready || self.view.input_on_present, WAITING_FOR_CONTROL);
                }
                if payload["op"] == "monitor" && self.view.supports_fast_switch {
                    ensure!(!self.view.secure && self.view.channel, INPUT_PAUSED);
                    ensure!(self.view.control_ready || self.view.input_on_present || self.view.switching_to.is_some(), WAITING_FOR_CONTROL);
                    let device = field(&payload, "device")?.to_owned();
                    if self.view.switching_to.as_ref().unwrap_or(&self.view.screen) == &device { return Ok(()); }
                    let request = uuid::Uuid::new_v4().to_string();
                    payload["switch_request"] = json!(request);
                    self.data(payload)?;
                    let session = self.live.as_mut().unwrap();
                    session.switch_request = Some(request);
                    session.ack_sent = false;
                    session.challenge = None;
                    self.view.switching_to = Some(device);
                    self.view.input_on_present = false;
                    self.view.cursor_shape = None;
                    self.view.control_ready = false;
                } else if payload["op"] == "session_end_lock" {
                    ensure!(self.view.control_ready && !self.view.secure && self.view.remote_lock_on_session_end.is_some(), "被控端尚未就绪或不支持退出锁屏设置");
                    let enabled = payload["enabled"].as_bool().context("缺少退出锁屏设置")?;
                    self.data(payload)?;
                    self.live.as_mut().unwrap().pending_end_lock = Some(enabled);
                } else if payload["op"] == "quality" {
                    let q = desk_client::quality::Quality::parse(field(&payload, "profile")?)
                        .context("未知画质")?;
                    self.data(payload)?;
                    let session = self.live.as_mut().unwrap();
                    session.adaptive.prefer(q);
                    if self.s.device_quality.insert(session.peer.clone(), q) != Some(q) {
                        self.s.save(&self.dir)?;
                    }
                } else {
                    self.data(payload)?;
                }
            }
            Command::File { path } => self.queue_files(vec![path])?,
            Command::QueueFiles { paths } => self.queue_files(paths)?,
            Command::OpenInbox => {
                let inbox = self.dir.join("Received");
                std::fs::create_dir_all(&inbox)?;
                let windows = std::env::var_os("SystemRoot").context("缺少 Windows 系统目录")?;
                std::process::Command::new(PathBuf::from(windows).join("explorer.exe"))
                    .arg(inbox).spawn()?;
            }
            Command::CancelFiles => {
                self.cancel_transfers();
                self.files.status = "传输已取消".into();
            }
            Command::Mute { enabled } => {
                self.worker(json!({"type":"mute","muted":enabled}))?;
                self.view.muted = enabled;
            }
            Command::LabClipboard { text } => {
                ensure!(self.lab, "仅适用于显式单机测试配置");
                self.lab_clip = text;
            }
            Command::Quit => {
                self.close_from_ui("已退出").await;
                self.quit = true;
            }
        }
        Ok(())
    }
    async fn event(&mut self, e: NetEvent) -> Result<()> {
        if self.closing_viewer.as_ref().is_some_and(|c| c.acknowledged_by(&e)) {
            self.closing_viewer = None;
        }
        match e {
            NetEvent::SignalWritten { session, kind } => {
                if self.live.as_ref().is_some_and(|s| s.id == session) {
                    self.record_phase("sent", kind);
                }
            }
            NetEvent::Online(sender) => {
                self.wire = Some(sender);
                self.view.status = "信令已连接".into();
            }
            NetEvent::Offline(reason) => {
                self.wire = None;
                self.stop_session(SessionStop::Interrupted, &reason);
                self.requested.clear();
                self.view.status = reason;
            }
            NetEvent::Received(v) => match v["type"].as_str().unwrap_or("") {
                "request" => {
                    let id = field(&v, "session_id")?.to_owned();
                    let peer = field(&v, "peer_id")?.to_owned();
                    let allow = !self.view.viewer_only
                        && self.s.allow
                        && self.requested.is_empty()
                        && self.live.is_none()
                        && self
                            .grace
                            .as_ref()
                            .is_none_or(|g| g.peer == peer && Instant::now() < g.until);
                    self.signal(json!({"type":if allow{"accept"}else{"reject"},"session_id":id}))?;
                    if allow {
                        self.live = Some(Connection::pending(id, peer, true));
                    }
                }
                "pending" => {
                    self.live = Some(Connection::pending(
                        field(&v, "session_id")?.into(),
                        std::mem::take(&mut self.requested),
                        false,
                    ));
                    if self.cancel_dial {
                        self.cancel_dial = false;
                        self.end(SessionStop::Closed, "已取消连接");
                    }
                }
                "accepted" => {
                    let s = self.live.as_ref().context("未知会话")?;
                    ensure!(s.id == field(&v, "session_id")?, "会话编号不匹配");
                    let host = s.host;
                    self.record_phase("received", "accepted");
                    if let Err(e) = self.start_media(host, &v["ice_servers"]) {
                        self.record_phase("local", "media_start_failed");
                        if host && !self.lab && self.guard.privacy_active() {
                            let _ = self.guard.finish(true);
                        }
                        self.end(SessionStop::Forced, "媒体初始化失败");
                        return Err(e);
                    }
                    self.view.status = "正在协商音视频连接".into();
                }
                "signal" => {
                    if self.live.as_ref().is_some_and(|s| v["session_id"] == s.id) {
                        let d = &v["data"];
                        if let Some(kind) = crate::network::signal_kind(d) {
                            self.record_phase("received", kind);
                        }
                        let cmd = match d["type"].as_str() {
                            Some("offer" | "answer") => {
                                json!({"type":"sdp","kind":d["type"],"sdp":d["sdp"]})
                            }
                            Some("candidate") => {
                                json!({"type":"ice","candidate":d["candidate"]["candidate"],"mline":d["candidate"]["sdpMLineIndex"]})
                            }
                            _ => bail!("无效 ICE/SDP 消息"),
                        };
                        if self.live.as_ref().unwrap().worker.is_none() {
                            let p = &mut self.live.as_mut().unwrap().pending_signals;
                            ensure!(p.len() < 128, "候选过多");
                            p.push(cmd);
                        } else {
                            self.worker(cmd)?;
                        }
                    }
                }
                "ended" => {
                    let stop = match v["reason"].as_str() {
                        Some("ended") => SessionStop::Closed,
                        Some("disconnected" | "timeout") => SessionStop::Interrupted,
                        _ => SessionStop::Forced,
                    };
                    if self.live.as_ref().is_some_and(|s| v["session_id"] == s.id) {
                        let reason = v["reason"].as_str().unwrap_or("ended");
                        self.stop_session(stop, &format!("会话已结束 · {reason}"));
                    } else if stop != SessionStop::Interrupted
                        && self
                            .grace
                            .as_ref()
                            .is_some_and(|g| v["session_id"] == g.prior_session)
                    {
                        self.end(stop, "远端已结束会话");
                    }
                }
                "error" => {
                    self.requested.clear();
                    bail!("信令：{}", v["code"]);
                }
                _ => {}
            },
        }
        Ok(())
    }
    pub async fn run(mut self, mut commands: UnboundedReceiver<Command>) {
        if !self.s.token.is_empty() || self.s.prelogin {
            self.connect_signal();
        }
        let desktop_change = Arc::new(tokio::sync::Notify::new());
        let console_events = if !self.lab && !self.view.viewer_only {
            let signal = desktop_change.clone();
            desk_windows::ConsoleNotifications::subscribe(move || signal.notify_one()).ok()
        } else {
            None
        };
        let mut timer = tokio::time::interval(Duration::from_millis(40));
        timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        // Console patches should not wait behind the general UI/housekeeping tick.
        let mut console_frames = tokio::time::interval(Duration::from_millis(8));
        console_frames.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        self.publish();
        while !self.quit {
            let result = tokio::select! {
                c=commands.recv()=>match c {
                    Some(c) => {
                        let motion = !self.lab && matches!(&c, Command::Remote { payload } if payload["op"] == "point");
                        let result = self.command(c).await;
                        if motion && result.is_ok() { continue; }
                        result
                    }
                    None => { self.close_from_ui("应用关闭").await; break; }
                },
                Some(n)=self.net.recv(),if self.signal_task.is_some()=>self.event(n).await,
                Some(m)=media_next(&mut self.live)=>{
                    // A successful real pointer move only updates the cursor lease.
                    // Publishing cloned device/file/mode lists for every move stalls dragging.
                    let motion = !self.lab && is_pointer_position(&m) && self.live.as_ref().is_some_and(|s| s.host);
                    let result = self.media_event(m);
                    if motion && result.is_ok() { continue; }
                    result
                },
                _=desktop_change.notified()=>{
                    let saw_lock = console_events.as_ref().is_some_and(|events| events.take_lock_notice());
                    self.recheck_host_desktop(saw_lock);
                    Ok(())
                },
                _=console_frames.tick(), if self.live.as_ref().is_some_and(|s| s.console_host.is_some()) => {
                    self.poll_native_console();
                    continue;
                },
                _=timer.tick()=>{
                    if self.closing_viewer.as_ref().is_some_and(|c| tokio::time::Instant::now() >= c.deadline) {
                        self.closing_viewer = None;
                    }
                    self.timers();
                    if self.wire.is_some() && self.last_poll.elapsed()>Duration::from_secs(5) && self.live.is_none(){
                        self.last_poll=Instant::now();self.refresh().await
                    }else{Ok(())}
                },
            };
            if let Err(e) = result {
                self.view.status = format!("{e:#}");
            }
            self.prepare_media();
            self.publish();
        }
        self.view.shutdown = true;
        self.publish();
        // Closing the whole app also gives the queued end message a chance to reach the host.
        if let Some(closing) = self.closing_viewer.take() {
            while let Ok(Some(event)) = tokio::time::timeout_at(closing.deadline, self.net.recv()).await {
                if closing.acknowledged_by(&event) { break; }
            }
        }
    }
}

impl Engine {
    async fn sync_enrollment(&self, settings: &Settings) -> Result<()> {
        if self.lab || self.view.viewer_only || settings.prelogin { return Ok(()); }
        let settings = settings.clone();
        let profile = self.dir.clone();
        tokio::task::spawn_blocking(move || crate::host_service::configure_and_save(&settings, &profile)).await?
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn old_auto_and_saved_bitrates_follow_the_connected_hosts_capability() {
        let mut view = View::default();
        let old_auto: VideoLimits = serde_json::from_value(json!({"max_fps":60,"max_kbps":null})).unwrap();
        assert_eq!(view.limits_for_display(old_auto).max_kbps, Some(30_000));
        let saved = VideoLimits { max_kbps: Some(125_000), ..old_auto };
        assert_eq!(view.limits_for_display(saved).max_kbps, Some(38_000));
        view.max_video_kbps = Some(desk_stream_settings::MAX_KBPS);
        assert_eq!(view.limits_for_display(saved).max_kbps, Some(125_000));
    }

    #[test]
    fn remote_display_caps_and_legacy_hosts_restore_only_supported_presets() {
        let mut view = View {
            screen: "A".into(),
            screens: vec![json!({"id":"A","width":1920,"height":1080})],
            modes: vec![json!({"width":1920,"height":1080,"hz":59}), json!({"width":1280,"height":720,"hz":144})],
            ..View::default()
        };
        let saved = VideoLimits { max_fps: Some(120), max_kbps: Some(5000) };
        assert_eq!(view.limits_for_display(saved).max_fps, Some(60));
        view.display_max_fps = Some(120);
        assert_eq!(view.limits_for_display(VideoLimits::default()).max_fps, Some(60));
        assert_eq!(view.limits_for_display(saved), saved);
        view.display_max_fps = Some(90);
        assert_eq!(view.limits_for_display(saved).max_fps, Some(90));
        view.display_max_fps = Some(50);
        assert_eq!(view.limits_for_display(saved).max_fps, Some(30));
        view.display_max_fps = Some(120);
        assert_eq!(view.limits_for_display(saved), saved);
    }

    fn media_input_queue(host: bool) -> (Option<Connection>, UnboundedSender<Value>) {
        let (mut worker, _commands) = Worker::test_channel();
        let (send, events) = mpsc::unbounded_channel();
        worker.events = events;
        let mut session = Connection::pending("test".into(), "peer".into(), host);
        session.worker = Some(worker);
        (Some(session), send)
    }

    fn point_event(x: f64) -> Value {
        json!({"type":"data","payload":{"op":"point","x":x,"y":0.5}})
    }

    #[tokio::test]
    async fn host_mouse_backlog_preserves_each_barrier_and_the_position_before_it() {
        let (mut session, send) = media_input_queue(true);
        let barriers = [
            json!({"type":"data","payload":{"op":"button","button":"left","down":true}}),
            json!({"type":"data","payload":{"op":"key","vk":119,"down":true}}),
            json!({"type":"data","payload":{"op":"wheel","dy":120,"dx":0}}),
            json!({"type":"data","payload":{"op":"release"}}),
            json!({"type":"data","payload":{"op":"monitor","device":"other"}}),
            json!({"type":"data","payload":{"op":"point","x":-1.0,"y":0.5}}),
            json!({"type":"data","payload":{"op":"future_control"}}),
            json!({"type":"geometry","source_width":1920}),
            json!({"type":"channel","open":false}),
        ];
        for barrier in &barriers {
            for step in 0..32 {
                send.send(point_event(f64::from(step) / 32.0)).unwrap();
            }
            send.send(barrier.clone()).unwrap();
        }
        for barrier in barriers {
            assert_eq!(media_next(&mut session).await, Some(point_event(31.0 / 32.0)));
            assert_eq!(media_next(&mut session).await, Some(barrier));
        }
        send.send(point_event(0.7)).unwrap();
        // An isolated point must finish on the first poll, with no pacing delay.
        let immediate = futures_util::FutureExt::now_or_never(media_next(&mut session));
        assert_eq!(immediate, Some(Some(point_event(0.7))));
    }

    #[tokio::test]
    async fn sustained_mouse_burst_yields_and_delivers_the_release_in_order() {
        let (mut session, send) = media_input_queue(true);
        for i in 0..145 {
            send.send(point_event(f64::from(i) / 145.0)).unwrap();
        }
        let release = json!({"type":"data","payload":{"op":"button","button":"left","down":false}});
        send.send(release.clone()).unwrap();
        send.send(point_event(0.0)).unwrap();
        for i in [63, 127, 144] {
            assert_eq!(media_next(&mut session).await, Some(point_event(f64::from(i) / 145.0)));
        }
        assert_eq!(media_next(&mut session).await, Some(release));
        assert_eq!(media_next(&mut session).await, Some(point_event(0.0)));
    }

    #[tokio::test]
    async fn delayed_media_is_scoped_to_the_original_host_session() {
        let (mut session, send) = media_input_queue(true);
        send.send(point_event(0.1)).unwrap();
        send.send(json!({"type":"data","payload":{"op":"button","button":"left","down":true}})).unwrap();
        assert_eq!(media_next(&mut session).await, Some(point_event(0.1)));
        drop(session);
        let (mut viewer, fresh) = media_input_queue(false);
        fresh.send(point_event(0.2)).unwrap();
        fresh.send(point_event(0.3)).unwrap();
        assert_eq!(media_next(&mut viewer).await, Some(point_event(0.2)));
        assert_eq!(media_next(&mut viewer).await, Some(point_event(0.3)));
    }

    fn lab_host(dir: PathBuf) -> Engine {
        let mut engine =
            Engine::new(dir, Settings::default(), Default::default(), true, None).unwrap();
        let mut c = Connection::pending("old-session".into(), "controller".into(), true);
        c.channel = true;
        c.armed = true;
        c.frame_ack = true;
        c.desktop_confirmed = true;
        c.selected = "screen-2".into();
        engine.live = Some(c);
        engine
    }

    #[tokio::test]
    async fn closing_a_viewer_window_only_ends_its_own_outbound_session() {
        let dir = tempfile::tempdir().unwrap();
        let mut e = lab_host(dir.path().to_owned());
        let close = |ticket| Command::CloseViewer { id: "controller".into(), ticket };
        e.view.viewer_ticket = 8;
        e.hwnd = 123;
        e.live.as_mut().unwrap().host = false;

        e.command(close(7)).await.unwrap();
        assert_eq!(e.hwnd, 123);
        assert_eq!(e.outbound_target(), Some("controller"));
        e.command(close(8)).await.unwrap();
        assert_eq!(e.hwnd, 0);
        assert!(e.live.is_none());

        e.live = Some(Connection::pending("incoming".into(), "controller".into(), true));
        e.command(close(8)).await.unwrap();
        assert!(e.live.as_ref().unwrap().host);
    }

    #[tokio::test]
    async fn orderly_viewer_close_waits_for_its_own_server_ack_before_dropping_media() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut engine = lab_host(dir.path().to_owned());
        let (signal, mut wire) = mpsc::unbounded_channel();
        engine.wire = Some(signal);
        let (mut worker, mut media) = Worker::test_channel();
        let (frames, events) = mpsc::unbounded_channel();
        worker.events = events;
        let live = engine.live.as_mut().unwrap();
        live.host = false;
        live.worker = Some(worker);
        engine.view.control_ready = true;
        engine.view.remote_lock_on_session_end = Some(true);
        let toggle = json!({"op":"session_end_lock","enabled":false});
        engine.command(Command::Remote { payload: toggle.clone() }).await?;
        assert_eq!(media.try_recv()?["payload"], toggle);
        let ack = async {
            assert!(tokio::time::timeout(Duration::from_millis(25), wire.recv()).await.is_err());
            frames.send(json!({"type":"data","payload":toggle})).unwrap();
        };
        let (closed, ()) = tokio::join!(engine.command(Command::End), ack);
        closed?;
        assert!(engine.live.is_none());
        assert_eq!(wire.try_recv()?, json!({"type":"end","session_id":"old-session"}));
        assert_eq!(media.try_recv()?["type"], "mute");
        for id in ["another-session", "old-session"] {
            assert!(media.try_recv().is_err());
            engine.event(NetEvent::Received(json!({"type":"ended","session_id":id,"reason":"ended"}))).await?;
        }
        assert_eq!(media.try_recv()?["type"], "close");
        Ok(())
    }

    #[tokio::test]
    async fn viewer_window_survives_transport_loss_and_can_cancel_reconnect() {
        let dir = tempfile::tempdir().unwrap();
        let mut e = lab_host(dir.path().to_owned());
        e.live.as_mut().unwrap().host = false;
        e.view.viewer_ticket = 9;
        e.stop_session(SessionStop::Interrupted, "offline");
        assert!(e.live.is_none());
        assert_eq!(e.outbound_target(), Some("controller"));
        e.command(Command::CloseViewer { id: "controller".into(), ticket: 9 }).await.unwrap();
        assert_eq!(e.outbound_target(), None);
    }

    #[test]
    fn only_viewer_accepts_capture_state_and_discards_it_after_disconnect() {
        let dir = tempfile::tempdir().unwrap();
        let mut e = lab_host(dir.path().to_owned());
        let msg = json!({"type":"data","payload":{"op":"capture_state","capture_source":"gdiscreencapsrc","encoder":"x264enc","compatibility":true}});
        assert!(e.media_event(msg.clone()).is_err());
        assert!(e.view.host_video.is_none());
        e.live.as_mut().unwrap().host = false;
        e.media_event(msg).unwrap();
        assert!(e.view.host_video.as_ref().unwrap().compatibility);
        assert!(e.media_event(json!({"type":"data","payload":{"op":"capture_state","encoder":"not a plugin name","capture_source":"gdiscreencapsrc","compatibility":false}})).is_err());
        e.stop_session(SessionStop::Closed, "test");
        assert!(e.view.host_video.is_none());
    }

    #[tokio::test]
    async fn host_persists_the_confirmed_exit_lock_choice_before_acknowledging_it() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut host = lab_host(dir.path().to_owned());
        // An installation upgraded from a version without the setting.
        host.s = serde_json::from_value(json!({"allow": true}))?;
        let (worker, mut sent) = Worker::test_channel();
        host.live.as_mut().unwrap().worker = Some(worker);
        let request = |enabled| json!({"type":"data","payload":{"op":"session_end_lock","enabled":enabled}});
        assert!(!host.s.lock_on_session_end);
        host.live.as_mut().unwrap().frame_ack = false;
        assert!(host.media_event(request(true)).is_err());
        assert_eq!(sent.try_recv()?["payload"]["op"], "notice");
        assert!(!Settings::load(dir.path())?.lock_on_session_end);
        host.live.as_mut().unwrap().frame_ack = true;
        for enabled in [true, false] {
            host.media_event(request(enabled))?;
            assert_eq!(sent.try_recv()?["payload"], json!({"op":"session_end_lock","enabled":enabled}));
            assert_eq!(Settings::load(dir.path())?.lock_on_session_end, enabled);
        }
        Ok(())
    }

    #[tokio::test]
    async fn viewer_can_type_after_a_late_ack_or_desktop_unlock() {
        let dir = tempfile::tempdir().unwrap();
        let mut viewer = lab_host(dir.path().to_owned());
        let (worker, mut sent) = Worker::test_channel();
        let live = viewer.live.as_mut().unwrap();
        live.worker = Some(worker);
        live.host = false;
        live.challenge = Some("current".into());
        live.ack_sent = true;
        let key = || Command::Remote {
            payload: json!({"op":"key", "vk":119, "down":true, "extended":false}),
        };
        viewer.view.status = viewer.command(key()).await.unwrap_err().to_string();
        viewer.media_event(json!({"type":"data","payload":{"op":"control_ready","nonce":"current"}})).unwrap();
        assert!(!viewer.view.status.contains("等待"), "{}", viewer.view.status);
        viewer.media_event(json!({"type":"data","payload":{"op":"control_ready","nonce":"older"}})).unwrap();
        viewer.command(key()).await.unwrap();
        assert_eq!(sent.try_recv().unwrap()["payload"]["op"], "key");
        viewer.media_event(json!({"type":"data","payload":{"op":"desktop","secure":true}})).unwrap();
        viewer.view.status = viewer.command(key()).await.unwrap_err().to_string();
        assert!(viewer.view.status.contains("安全桌面"));
        assert!(sent.try_recv().is_err());
        viewer.media_event(json!({"type":"data","payload":{"op":"desktop","secure":false}})).unwrap();
        viewer.command(key()).await.unwrap();
        assert!(!viewer.view.status.contains("暂停"));
        assert_eq!(sent.try_recv().unwrap()["payload"]["vk"], 119);
    }

    #[tokio::test]
    async fn native_locked_host_stays_connected_and_resumes_after_local_unlock() {
        for state in ["locked", "sign_in", "secure_desktop"] {
        let dir = tempfile::tempdir().unwrap();
        let mut viewer = lab_host(dir.path().to_owned());
        viewer.hwnd = 1;
        let (worker, mut sent) = Worker::test_channel();
        let live = viewer.live.as_mut().unwrap();
        live.host = false;
        live.worker = Some(worker);
        let msg = |payload| json!({"type":"data","payload":payload});
        let notice = "Windows 已锁定。请在被控电脑上解锁，当前连接将自动恢复桌面。";
        viewer.media_event(msg(json!({"op":"desktop","state":state,"secure":true,"lock_epoch":null,"lock_notice":notice}))).unwrap();
        assert!(viewer.view.secure && viewer.live.is_some() && !viewer.view.control_ready);
        assert_eq!(viewer.view.lock_message, notice);
        let stale = uuid::Uuid::new_v4();
        assert!(viewer.command(Command::OpenLockConsole { epoch: stale }).await.is_err());
        assert!(viewer.command(Command::LockInput { epoch: stale, layout_id: None, input: crate::lock_console::Input::Key {symbol: 0xff0d} }).await.is_err());
        assert!(sent.try_recv().is_err());
        viewer.media_event(msg(json!({"op":"desktop","state":"interactive","secure":false}))).unwrap();
        assert!(viewer.live.is_some() && viewer.view.waiting_unlock_frame && !viewer.view.control_ready);
        assert!(viewer.view.lock_message.is_empty() && viewer.view.lock_epoch.is_none());
        viewer.media_event(msg(json!({"op":"frame_check","nonce":"unlocked","epoch":2}))).unwrap();
        assert_eq!(sent.try_recv().unwrap()["type"], "watch_frame");
        viewer.media_event(json!({"type":"frame_presented","nonce":"stale"})).unwrap();
        assert!(viewer.view.waiting_unlock_frame && sent.try_recv().is_err());
        viewer.media_event(json!({"type":"frame_presented","nonce":"unlocked","width":1920,"height":1080})).unwrap();
        assert_eq!(sent.try_recv().unwrap()["payload"]["op"], "frame_ready");
        viewer.media_event(msg(json!({"op":"control_ready","nonce":"unlocked"}))).unwrap();
        assert!(viewer.view.control_ready && !viewer.view.waiting_unlock_frame);
        }
    }

    #[tokio::test]
    async fn authenticated_login_handoff_preserves_a_cancellable_window_beyond_network_grace() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut viewer = lab_host(dir.path().to_owned());
        let (worker, mut sent) = Worker::test_channel();
        let live = viewer.live.as_mut().unwrap();
        live.host = false;
        live.peer = "boot-host".into();
        live.worker = Some(worker);
        viewer.view.secure = true;
        viewer.view.viewer_ticket = 7;
        viewer.redial = Some(("boot-host".into(), Instant::now() + Duration::from_secs(3), Instant::now()));
        viewer.media_event(json!({"type":"data","payload":{"op":"login_handoff"}}))?;
        assert_eq!(sent.try_recv()?["payload"]["op"], "login_handoff_ack");
        viewer.stop_session(SessionStop::Interrupted, "handoff");
        let (_, deadline, _) = viewer.redial.as_ref().context("missing handoff retry")?;
        assert!(deadline.saturating_duration_since(Instant::now()) > Duration::from_secs(110));
        assert_eq!(viewer.outbound_target(), Some("boot-host"));
        viewer.command(Command::CloseViewer { id: "boot-host".into(), ticket: 7 }).await?;
        assert!(viewer.redial.is_none() && viewer.outbound_target().is_none());
        Ok(())
    }

    #[tokio::test]
    async fn login_handoff_keeps_a_passive_picture_until_the_same_peer_resumes() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut viewer = lab_host(dir.path().to_owned());
        let (worker, mut sent) = Worker::test_channel();
        let live = viewer.live.as_mut().unwrap();
        live.host = false;
        live.peer = "boot-host".into();
        live.worker = Some(worker);
        live.login_handoff = true;
        viewer.view.secure = true;
        viewer.view.desktop_state = Some(desk_windows::DesktopState::SignIn);
        viewer.view.viewer_ticket = 7;
        let epoch = uuid::Uuid::new_v4();
        viewer.view.lock_epoch = Some(epoch);
        let rgb = image::RgbImage::from_pixel(8, 8, image::Rgb([48, 64, 96]));
        let mut jpeg = Vec::new();
        image::codecs::jpeg::JpegEncoder::new(&mut jpeg).encode_image(&rgb)?;
        use base64::Engine as _;
        let picture = Arc::new(crate::lock_console::Picture::decode(
            &base64::engine::general_purpose::STANDARD.encode(jpeg), 1, None)?);
        viewer.view.lock_picture = Some(picture.clone());
        viewer.view.lock_visible = true;
        viewer.media_event(json!({"type":"data","payload":{"op":"desktop","state":"inactive_session","secure":true}}))?;
        viewer.media_event(json!({"type":"data","payload":{"op":"login_handoff"}}))?;
        assert_eq!(sent.try_recv()?["payload"]["op"], "login_handoff_ack");
        viewer.stop_session(SessionStop::Interrupted, "handoff");
        viewer.publish();
        assert!(viewer.view.login_transition.is_some(), "handoff replaced Windows with a connection page");
        assert!(!viewer.view.control_ready && !viewer.view.lock_visible && viewer.view.lock_epoch.is_none());
        assert!(viewer.command(Command::LockInput { epoch, layout_id: None,
            input: crate::lock_console::Input::Key { symbol: 0xff0d } }).await.is_err());
        viewer.command(Command::CloseViewer { id: "boot-host".into(), ticket: 7 }).await?;
        viewer.publish();
        assert!(viewer.view.login_transition.is_none(), "closing must discard the old sign-in picture");
        Ok(())
    }

    #[tokio::test]
    async fn cold_and_just_unlocked_hosts_cannot_exchange_desktop_data_until_first_paint()
    -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut viewer = lab_host(dir.path().to_owned());
        let (worker, mut sent) = Worker::test_channel();
        let mut session = Connection::pending("session".into(), "laptop".into(), false);
        session.worker = Some(worker);
        session.channel = true;
        viewer.live = Some(session);
        let file = dir.path().join("probe.txt");
        std::fs::write(&file, "probe")?;
        let msg = |payload| json!({"type":"data","payload":payload});
        let clip = || json!({"op":"clip","text":"probe"});
        let offer = || {
            let record = Wire::Offer { id: uuid::Uuid::new_v4(), name: "probe.txt".into(), size: 5 };
            json!({"op":"file","message":record})
        };
        // An open data channel alone says nothing about whether Windows is locked.
        for transition in [None, Some("locked"), Some("sign_in"), Some("secure_desktop"), Some("interactive")] {
            if let Some(state) = transition {
                viewer.media_event(msg(json!({"op":"desktop","state":state,"secure":state!="interactive"})))?;
            }
            if viewer.view.secure {
                viewer.media_event(msg(json!({"op":"frame_check","nonce":"old"})))?;
                viewer.media_event(json!({"type":"frame_presented","nonce":"old"}))?;
            }
            assert!(viewer.queue_files(vec![file.clone()]).is_err());
            assert!(viewer.command(Command::Remote { payload: offer() }).await.is_err());
            assert!(viewer.command(Command::Remote { payload: clip() }).await.is_err());
            assert!(viewer.media_event(msg(clip())).is_err());
            assert!(viewer.media_event(msg(offer())).is_err());
            viewer.lab_clip = "local probe".into();
            viewer.last_clip_poll = Instant::now() - Duration::from_secs(1);
            viewer.timers();
            assert_eq!(viewer.lab_clip, "local probe");
            assert!(viewer.files.progress().is_empty() && sent.try_recv().is_err());
        }
        viewer.media_event(msg(json!({"op":"frame_check","nonce":"fresh","epoch":1})))?;
        assert_eq!(sent.try_recv()?["type"], "watch_frame");
        viewer.media_event(json!({"type":"frame_presented","nonce":"fresh"}))?;
        assert_eq!(sent.try_recv()?["payload"]["op"], "frame_ready");
        viewer.media_event(msg(json!({"op":"control_ready","nonce":"old"})))?;
        assert!(viewer.queue_files(vec![file.clone()]).is_err());
        viewer.media_event(msg(json!({"op":"control_ready","nonce":"fresh"})))?;
        viewer.last_clip_poll = Instant::now() - Duration::from_secs(1);
        viewer.timers();
        assert!(sent.try_recv().is_err(), "text copied before confirmation must stay local");
        viewer.lab_clip = "新桌面".into();
        viewer.last_clip_poll = Instant::now() - Duration::from_secs(1);
        viewer.timers();
        assert_eq!(sent.try_recv()?["payload"], json!({"op":"clip","text":"新桌面"}));
        viewer.command(Command::Remote { payload: clip() }).await?;
        assert_eq!(sent.try_recv()?["payload"], clip());
        viewer.media_event(msg(clip()))?;
        assert_eq!(viewer.lab_clip, "probe");
        viewer.queue_files(vec![file])?;
        let pending = sent.try_recv()?["payload"]["message"].clone();
        assert_eq!(pending["op"], "offer");
        // Switching ordinary monitors needs a new video frame but keeps the same transfer.
        viewer.media_event(msg(json!({"op":"frame_check","nonce":"other-screen","epoch":2})))?;
        assert_eq!(sent.try_recv()?["type"], "watch_frame");
        let ack = json!({"op":"file","message":{"op":"ack","id":pending["id"],"offset":0}});
        viewer.media_event(msg(ack))?;
        assert_eq!(sent.try_recv()?["payload"]["message"]["op"], "chunk");
        viewer.media_event(msg(json!({"op":"desktop","state":"locked","secure":true})))?;
        let cancel = json!({"op":"file","message":{"op":"cancel","id":pending["id"]}});
        assert_eq!(sent.try_recv()?["payload"], cancel);
        assert!(viewer.files.progress().is_empty());
        let mut padded = cancel.clone();
        padded["message"]["bytes"] = json!("must stay local");
        viewer.command(Command::Remote { payload: padded }).await?;
        assert_eq!(sent.try_recv()?["payload"], cancel);
        viewer.media_event(msg(cancel))?;
        Ok(())
    }

    #[test]
    fn lock_between_two_interactive_samples_revokes_the_previous_host_frame() -> Result<()> {
        use desk_windows::DesktopState;
        let dir = tempfile::tempdir()?;
        let mut host = lab_host(dir.path().to_owned());
        let (worker, mut sent) = Worker::test_channel();
        let live = host.live.as_mut().unwrap();
        live.worker = Some(worker);
        live.challenge = Some("old-frame".into());
        host.view.desktop_state = Some(DesktopState::Interactive);
        host.view.control_ready = true;
        let data = |payload| json!({"type":"data","payload":payload});
        let clipboard = || json!({"op":"clip","text":"remote"});
        let acknowledge = |nonce: &str| data(json!({"op":"frame_ready","nonce":nonce}));

        assert!(host.recheck_host_desktop(true));
        assert_eq!(host.view.desktop_state, Some(DesktopState::ProtectedOrUnavailable));
        assert!(!host.view.control_ready);
        assert_eq!(sent.try_recv()?["type"], "pause_desktop");
        assert_eq!(sent.try_recv()?["payload"]["secure"], true);
        assert!(host.data(clipboard()).is_err());
        assert!(host.media_event(data(clipboard())).is_err());
        host.media_event(acknowledge("old-frame"))?;
        assert!(sent.try_recv().is_err());

        assert!(host.recheck_host_desktop(false));
        assert_eq!(host.view.desktop_state, Some(DesktopState::Interactive));
        assert_eq!(sent.try_recv()?["payload"]["secure"], false);
        let resume = sent.try_recv()?;
        assert_eq!(resume["type"], "resume_desktop");
        let check = sent.try_recv()?["payload"].clone();
        assert_eq!(check["op"], "frame_check");
        assert_eq!(check["epoch"], resume["epoch"]);
        assert_ne!(check["nonce"], "old-frame");
        assert_eq!(sent.try_recv()?["type"], "display_rate");
        assert_eq!(sent.try_recv()?["payload"]["op"], "screens");
        host.media_event(acknowledge("old-frame"))?;
        assert!(!host.can_exchange_desktop_data() && sent.try_recv().is_err());
        host.media_event(acknowledge(check["nonce"].as_str().unwrap()))?;
        assert_eq!(sent.try_recv()?["payload"]["op"], "control_ready");
        assert!(host.view.control_ready && host.can_exchange_desktop_data());
        host.media_event(data(clipboard()))?;
        assert_eq!(host.lab_clip, "remote");
        Ok(())
    }

    #[tokio::test]
    async fn locked_console_requires_visible_pixels_and_discards_keys_on_unlock() {
        let dir=tempfile::tempdir().unwrap();
        let mut viewer=lab_host(dir.path().to_owned());
        viewer.hwnd=1;
        let (worker,mut sent)=Worker::test_channel();
        let live=viewer.live.as_mut().unwrap();
        live.host=false;
        live.worker=Some(worker);
        let epoch=uuid::Uuid::new_v4();
        let msg=|p| json!({"type":"data","payload":p});
        viewer.media_event(msg(json!({"op":"desktop","state":"locked","secure":true,"lock_epoch":epoch}))).unwrap();
        let key=|| Command::LockInput{epoch,layout_id:None,input:crate::lock_console::Input::Key{symbol:49}};
        assert!(viewer.command(key()).await.is_err());
        assert_eq!(sent.try_recv().expect("an enrolled lock screen should open automatically")["payload"]["op"],"lock_open");
        viewer.media_event(msg(json!({"op":"desktop","state":"locked","secure":true,"lock_epoch":epoch}))).unwrap();
        viewer.command(Command::OpenLockConsole{epoch}).await.unwrap();
        assert!(sent.try_recv().is_err(), "repeat notices must not reopen the same lock");
        assert!(viewer.media_event(msg(json!({"op":"lock_frame","epoch":uuid::Uuid::new_v4(),"serial":1,"jpeg":""}))).is_err());
        let mut jpeg=Vec::new();
        image::codecs::jpeg::JpegEncoder::new(&mut jpeg).encode(&[1,2,3],1,1,image::ExtendedColorType::Rgb8).unwrap();
        let data=base64::Engine::encode(&base64::engine::general_purpose::STANDARD,jpeg);
        viewer.media_event(msg(json!({"op":"lock_frame","epoch":epoch,"serial":1,"jpeg":data}))).unwrap();
        assert!(!serde_json::to_string(&viewer.view).unwrap().contains(&data));
        assert!(sent.try_recv().is_err() && viewer.command(key()).await.is_err());
        viewer.command(Command::LockPresented {epoch,serial:1}).await.unwrap();
        assert_eq!(sent.try_recv().unwrap()["payload"]["op"],"lock_presented");
        viewer.command(key()).await.unwrap();
        assert_eq!(sent.try_recv().unwrap()["payload"]["op"],"lock_input");
        viewer.media_event(msg(json!({"op":"desktop","state":"interactive","secure":false}))).unwrap();
        assert!(viewer.view.lock_picture.is_none() && !viewer.view.control_ready);
        assert!(viewer.command(key()).await.is_err());
        assert!(sent.try_recv().is_err());
    }

    #[tokio::test]
    async fn detailed_lock_updates_ack_the_drawn_frame_and_recover_a_missing_base() {
        use base64::{Engine as _, engine::general_purpose::STANDARD};
        use image::{ExtendedColorType::Rgb8, ImageEncoder};
        let dir = tempfile::tempdir().unwrap();
        let mut viewer = lab_host(dir.path().to_owned());
        viewer.hwnd = 1;
        let (worker, mut sent) = Worker::test_channel();
        let live = viewer.live.as_mut().unwrap();
        live.host = false;
        live.worker = Some(worker);
        let epoch = uuid::Uuid::new_v4();
        let msg = |p| json!({"type":"data","payload":p});
        viewer.media_event(msg(json!({"op":"desktop","state":"locked","secure":true,"lock_epoch":epoch}))).unwrap();
        assert_eq!(sent.try_recv().unwrap()["payload"]["detail_v2"], true);
        let geometry = json!({"id":uuid::Uuid::new_v4(),"canvas":[64,32],"monitor":[0,0,64,32]});
        let mut jpeg = vec![];
        image::codecs::jpeg::JpegEncoder::new(&mut jpeg).encode(&[128;64*32*3],64,32,Rgb8).unwrap();
        let full = |serial| msg(json!({"op":"lock_frame","epoch":epoch,"serial":serial,"monitor_view_v1":true,"geometry":geometry,"jpeg":STANDARD.encode(&jpeg)}));
        viewer.media_event(full(1)).unwrap();
        assert!(!viewer.view.lock_visible);
        viewer.command(Command::LockPresented{epoch,serial:1}).await.unwrap();
        assert_eq!(sent.try_recv().unwrap()["payload"]["op"],"lock_presented");
        let mut png = vec![];
        image::codecs::png::PngEncoder::new(&mut png).write_image(&[50,120,200],1,1,Rgb8).unwrap();
        let patch = |serial,base| msg(json!({"op":"lock_frame","epoch":epoch,"serial":serial,"geometry":geometry,
            "patch":{"x":2,"y":0,"base":base,"png":STANDARD.encode(&png)}}));
        viewer.media_event(patch(2,1)).unwrap();
        let current = viewer.view.lock_picture.as_ref().unwrap();
        assert_eq!(current.serial,2);
        assert_eq!(&current.image.as_bytes(0).unwrap()[8..12], &[200,120,50,255]);
        assert!(sent.try_recv().is_err());
        viewer.command(Command::LockPresented{epoch,serial:2}).await.unwrap();
        assert_eq!(sent.try_recv().unwrap()["payload"]["serial"],2);
        viewer.media_event(patch(3,1)).unwrap();
        assert!(viewer.view.lock_picture.is_none() && !viewer.view.lock_visible);
        assert_eq!(sent.try_recv().unwrap()["payload"],json!({"op":"lock_full","epoch":epoch,"serial":3}));
        viewer.media_event(full(4)).unwrap();
        assert!(!viewer.view.lock_visible);
        viewer.command(Command::LockPresented{epoch,serial:4}).await.unwrap();
        assert!(viewer.view.lock_visible);
        viewer.command(Command::LockPresented{epoch,serial:4}).await.unwrap();
        let counted = &viewer.live.as_ref().unwrap().lock_frames;
        assert_eq!((counted.full, counted.patches, counted.painted), (2, 1, 3));
    }

    #[tokio::test]
    async fn lock_preview_fits_one_monitor_and_maps_clicks_on_a_legacy_host() {
        use crate::lock_console::Input;
        let dir = tempfile::tempdir().unwrap();
        let mut viewer = lab_host(dir.path().to_owned());
        let (worker, mut sent) = Worker::test_channel();
        let live = viewer.live.as_mut().unwrap();
        live.host = false;
        live.worker = Some(worker);
        viewer.view.screens = vec![
            json!({"x":-192,"y":-108,"width":192,"height":108,"primary":false}),
            json!({"x":0,"y":0,"width":192,"height":108,"primary":true}),
        ];
        let epoch = uuid::Uuid::new_v4();
        let msg = |p| json!({"type":"data","payload":p});
        viewer.media_event(msg(json!({"op":"desktop","state":"locked","secure":true,"lock_epoch":epoch}))).unwrap();
        assert!(sent.try_recv().is_err(), "headless sessions have no lock-screen surface");
        viewer.command(Command::Hwnd { value: 1 }).await.unwrap();
        assert_eq!(sent.try_recv().unwrap()["payload"]["op"], "lock_open");
        let mut jpeg = Vec::new();
        image::codecs::jpeg::JpegEncoder::new(&mut jpeg)
            .encode(&vec![74;384*216*3],384,216,image::ExtendedColorType::Rgb8).unwrap();
        let data = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, jpeg);
        viewer.media_event(msg(json!({"op":"lock_frame","epoch":epoch,"serial":1,"jpeg":data}))).unwrap();
        let picture = viewer.view.lock_picture.as_ref().unwrap();
        assert_eq!((picture.width,picture.height),(192,108), "preview contains the other monitor");
        viewer.command(Command::LockPresented { epoch, serial:1 }).await.unwrap();
        assert_eq!(sent.try_recv().unwrap()["payload"]["op"],"lock_presented");
        viewer.command(Command::LockInput { epoch, layout_id:None, input:Input::Click{x:0,y:0} }).await.unwrap();
        let input = sent.try_recv().unwrap()["payload"]["input"].clone();
        assert_eq!(input["x"].as_u64().unwrap()*383/65535,192);
        assert_eq!(input["y"].as_u64().unwrap()*215/65535,108);
        viewer.media_event(msg(json!({"op":"lock_frame","epoch":epoch,"serial":2,"jpeg":data,"monitor_view_v1":true}))).unwrap();
        let cropped_by_host=viewer.view.lock_picture.as_ref().unwrap();
        assert_eq!((cropped_by_host.width,cropped_by_host.height),(384,216));
        assert!(!viewer.view.lock_visible,"changed coordinates must wait for a new presentation");
        let id = uuid::Uuid::new_v4();
        let frame = |serial, id| msg(json!({"op":"lock_frame","epoch":epoch,"serial":serial,"jpeg":data,
            "monitor_view_v1":true,"geometry":{"id":id,"canvas":[768,216],"monitor":[384,0,384,216]}}));
        viewer.media_event(frame(3,id)).unwrap();
        viewer.command(Command::LockPresented { epoch, serial:3 }).await.unwrap();
        assert_eq!(sent.try_recv().unwrap()["payload"]["op"],"lock_presented");
        let click = |id| Command::LockInput {epoch, layout_id:Some(id), input:Input::Click{x:300,y:200}};
        viewer.command(click(id)).await.unwrap();
        assert_eq!(sent.try_recv().unwrap()["payload"]["layout_id"],id.to_string());
        let next = uuid::Uuid::new_v4();
        viewer.media_event(frame(4,next)).unwrap();
        assert!(!viewer.view.lock_visible, "equal image sizes can have different coordinate spaces");
        viewer.command(Command::LockPresented { epoch, serial:4 }).await.unwrap();
        assert_eq!(sent.try_recv().unwrap()["payload"]["op"],"lock_presented");
        assert!(viewer.command(click(id)).await.is_err());
        assert!(sent.try_recv().is_err());
        viewer.media_event(msg(json!({"op":"lock_error","epoch":epoch,"message":"控制台暂不可读","retryable":true}))).unwrap();
        viewer.live.as_mut().unwrap().lock_read_retry_at = Some(Instant::now());
        viewer.last_clip_poll = Instant::now() - Duration::from_secs(1);
        viewer.timers();
        assert_eq!(sent.try_recv().unwrap()["payload"]["op"],"lock_open");
        viewer.media_event(msg(json!({"op":"desktop","state":"interactive","secure":false}))).unwrap();
        assert!(viewer.live.as_ref().unwrap().lock_read_retry_at.is_none());
    }

    #[test]
    fn host_reports_rejected_keyboard_once_then_announces_recovery() {
        let dir = tempfile::tempdir().unwrap();
        let mut host = lab_host(dir.path().to_owned());
        let (worker, mut sent) = Worker::test_channel();
        let live = host.live.as_mut().unwrap();
        live.worker = Some(worker);
        live.frame_ack = false;
        let key = || json!({"type":"data","payload":{"op":"key","vk":119,"down":true}});
        for _ in 0..10 {
            assert!(host.media_event(key()).is_err());
        }
        let blocked = sent.try_recv().expect("host rejection must reach the viewer");
        assert_eq!(blocked["payload"]["op"], "notice");
        assert!(blocked["payload"]["message"].as_str().unwrap().contains("等待视频帧确认"));
        assert!(sent.try_recv().is_err());
        host.live.as_mut().unwrap().frame_ack = true;
        // A release for a rejected keydown is a no-op in the Windows adapter.
        host.media_event(json!({"type":"data","payload":{"op":"key","vk":119,"down":false}})).unwrap();
        assert!(sent.try_recv().is_err());
        for _ in 0..10 {
            host.media_event(key()).unwrap();
        }
        assert!(sent.try_recv().unwrap()["payload"]["message"].as_str().unwrap().contains("恢复"));
        assert!(sent.try_recv().is_err());
    }

    #[test]
    fn viewer_report_preserves_optional_qsv_mode_from_host_stats() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("viewer.jsonl");
        let mut host = lab_host(dir.path().to_owned());
        let mut viewer = lab_host(dir.path().to_owned());
        viewer.live.as_mut().unwrap().host = false;
        viewer.report = Some(Report::Gui(std::fs::File::create_new(&path).unwrap()));
        let (worker, mut sent) = Worker::test_channel();
        host.live.as_mut().unwrap().worker = Some(worker);
        for (encoder, property, expected) in [
            ("qsvh264enc", None, None),
            ("qsvh264enc", Some(true), Some(true)),
            ("qsvh264enc", Some(false), Some(false)),
            ("x264enc", Some(true), None),
        ] {
            let mut stats = json!({"type":"stats","encoder":encoder,"capture_source":"d3d11screencapturesrc","compatibility":false});
            if let Some(value) = property { stats["qsv_low_latency"] = json!(value); }
            let stages = property.map(|_| json!({"prepare_ms":3.1,"readback_ms":2.0,"submit_ms":0.5,"receive_ms":4.0}));
            stats["pipeline"] = json!({"capture_ticks":100,"submitted_frames":100,"sent_frames":99,
                "encoder_restarts":0,"last_encoder_error":null,"encode_stages":stages,
                "private_detail":"private-driver-data"});
            host.media_event(stats).unwrap();
            let message = sent.try_recv().unwrap();
            assert_eq!(message["payload"]["op"], "capture_state");
            let field = expected.map(Value::Bool);
            assert_eq!(message["payload"].get("qsv_low_latency"), field.as_ref());
            viewer.media_event(message).unwrap();
            viewer.media_event(json!({"type":"stats","frames":10})).unwrap();
            let text = std::fs::read_to_string(&path).unwrap();
            let row: Value = serde_json::from_str(text.lines().last().unwrap()).unwrap();
            assert_eq!(row["host_video"]["encoder"], encoder);
            assert_eq!(row["host_video"].get("qsv_low_latency"), field.as_ref());
            assert_eq!(row["host_video"]["pipeline"]["encode_stages"], stages.unwrap_or(Value::Null));
            assert!(!text.contains("private-driver-data"));
        }
    }

    #[test]
    fn gui_report_includes_media_counters_and_omits_office_and_identity_secrets() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("capture.jsonl");
        let mut e = lab_host(dir.path().to_owned());
        e.live.as_mut().unwrap().channel = false;
        e.s.token = "private-token".into();
        e.s.secret = "private-device-secret".into();
        e.report = Some(Report::Gui(std::fs::File::create_new(&path).unwrap()));
        e.media_event(json!({"type":"stats","frames":42,"path":"lan","present_gap_p95_ms":17.2,"present_gap_max_ms":39.0,"clipboard":"private-clipboard","candidate":"private-address"})).unwrap();
        let data = std::fs::read_to_string(path).unwrap();
        let row: Value = serde_json::from_str(&data).unwrap();
        assert_eq!(row["frames"], 42);
        assert_eq!(row["present_gap_max_ms"], 39.0);
        assert_eq!(row["present_gap_p95_ms"], 17.2);
        assert_eq!(row["session"], "old-session");
        assert!(!data.contains("private-"));
    }

    #[tokio::test]
    async fn trace_correlates_start_failure_to_the_accepted_session_before_worker_stats() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("early-failure.jsonl");
        let mut e = lab_host(dir.path().to_owned());
        e.view.viewer_only = true;
        e.report = Some(Report::Gui(std::fs::File::create_new(&path).unwrap()));
        let mut accepted = json!({"type":"accepted","session_id":"wrong-session","ice_servers":[]});
        assert!(e.event(NetEvent::Received(accepted.clone())).await.is_err());
        accepted["session_id"] = json!("old-session");
        assert!(e.event(NetEvent::Received(accepted)).await.is_err());
        let text = std::fs::read_to_string(path).unwrap();
        let rows: Vec<Value> = text
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(rows.len(), 2);
        assert!(
            rows.iter()
                .all(|row| row["session"] == "old-session" && row["entry"] == "gui-phase")
        );
        assert_eq!(
            (&rows[0]["direction"], &rows[0]["stage"]),
            (&json!("received"), &json!("accepted"))
        );
        assert_eq!(
            (&rows[1]["direction"], &rows[1]["stage"]),
            (&json!("local"), &json!("media_start_failed"))
        );
    }

    #[tokio::test]
    async fn gui_phase_report_tracks_only_local_and_matching_signalling_milestones() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("phases.jsonl");
        let mut e = lab_host(dir.path().to_owned());
        let live = e.live.as_mut().unwrap();
        live.host = false;
        live.channel = false;
        e.report = Some(Report::Gui(std::fs::File::create_new(&path).unwrap()));
        e.media_event(json!({"type":"ready","detail":"private-codec-data"}))
            .unwrap();
        for kind in ["offer", "answer", "candidate"] {
            let msg = json!({"type":"signal","session_id":"old-session",
                "data":{"type":kind,"sdp":"private-sdp","candidate":{"candidate":"private-ice-address","sdpMLineIndex":0}}});
            e.event(NetEvent::Received(msg.clone())).await.unwrap();
            e.event(NetEvent::signal_written(&msg).unwrap())
                .await
                .unwrap();
        }
        let mut extra =
            json!({"type":"signal","session_id":"old-session","data":{"type":"private-stage"}});
        assert!(NetEvent::signal_written(&extra).is_none());
        assert!(e.event(NetEvent::Received(extra.clone())).await.is_err());
        extra["data"]["type"] = json!("offer");
        extra["session_id"] = json!("private-stale-session");
        e.event(NetEvent::Received(extra.clone())).await.unwrap();
        e.event(NetEvent::signal_written(&extra).unwrap())
            .await
            .unwrap();
        e.media_event(json!({"type":"channel","open":true}))
            .unwrap();
        e.media_event(json!({"type":"channel","open":true}))
            .unwrap();
        e.media_event(json!({"type":"channel","open":false}))
            .unwrap();
        let text = std::fs::read_to_string(path).unwrap();
        assert!(!text.contains("private-"));
        let phases: Vec<_> = text
            .lines()
            .map(|line| {
                let row: Value = serde_json::from_str(line).unwrap();
                assert_eq!(row.as_object().unwrap().len(), 8);
                assert_eq!(row["lab"], true);
                assert_eq!(row["entry"], "gui-phase");
                assert_eq!(row["session"], "old-session");
                assert_eq!(row["host"], false);
                (
                    row["direction"].as_str().unwrap().to_owned(),
                    row["stage"].as_str().unwrap().to_owned(),
                )
            })
            .collect();
        let expected = [
            ("local", "media_ready"),
            ("received", "offer"),
            ("sent", "offer"),
            ("received", "answer"),
            ("sent", "answer"),
            ("received", "candidate"),
            ("sent", "candidate"),
            ("local", "channel_open"),
            ("local", "channel_closed"),
        ];
        assert_eq!(
            phases,
            expected.map(|(dir, stage)| (dir.to_owned(), stage.to_owned()))
        );
    }

    #[tokio::test]
    async fn console_trace_uses_its_own_entry_and_never_writes_gui_stats() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("console-phases.jsonl");
        let mut e = lab_host(dir.path().to_owned());
        e.live.as_mut().unwrap().host = false;
        e.report = Some(Report::Console(std::fs::File::create_new(&path).unwrap()));
        e.media_event(json!({"type":"ready","detail":"private-text"}))
            .unwrap();
        e.media_event(json!({"type":"stats","frames":5})).unwrap();
        let contents = std::fs::read_to_string(path).unwrap();
        let row: Value = serde_json::from_str(&contents).unwrap();
        assert_eq!(row["entry"], "console-phase");
        assert_eq!(row["stage"], "media_ready");
        assert_eq!(row["host"], false);
        assert!(!contents.contains("private-text") && row.get("frames").is_none());
    }

    #[tokio::test]
    async fn viewer_only_rejects_hosting_even_with_a_saved_permission() {
        let dir = tempfile::tempdir().unwrap();
        let mut e = Engine::new(
            dir.path().into(),
            Settings::default(),
            Default::default(),
            false,
            None,
        )
        .unwrap();
        e.view.viewer_only = true;
        assert!(e.command(Command::Allow { enabled: true }).await.is_err());
        e.s.allow = true;
        let (tx, mut rx) = mpsc::unbounded_channel();
        e.wire = Some(tx);
        e.event(NetEvent::Received(
            json!({"type":"request","session_id":"s","peer_id":"p"}),
        ))
        .await
        .unwrap();
        assert_eq!(rx.recv().await.unwrap()["type"], "reject");
        assert!(e.live.is_none());
    }

    #[test]
    fn isolated_channel_close_discards_control_and_keeps_only_same_peer_resume() {
        let dir = tempfile::tempdir().unwrap();
        let mut engine = lab_host(dir.path().to_owned());
        engine
            .media_event(json!({"type":"channel","open":false}))
            .unwrap();
        assert!(engine.live.is_none());
        assert!(!engine.view.control_ready);
        let grace = engine.grace.as_ref().unwrap();
        assert_eq!((&*grace.peer, &*grace.screen), ("controller", "screen-2"));
        engine.end(SessionStop::Closed, "owner cancelled");
        assert!(engine.grace.is_none());
    }

    #[test]
    fn cold_host_negotiates_then_waits_for_a_new_frame() {
        let dir = tempfile::tempdir().unwrap();
        let mut e = lab_host(dir.path().to_owned());
        let (worker, mut commands) = Worker::test_channel();
        let mut c = Connection::pending("first".into(), "controller".into(), true);
        c.worker = Some(worker);
        let started = Instant::now() - Duration::from_secs(20);
        c.begin_negotiation(started, false);
        let startup_deadline = c.ready_deadline.unwrap();
        e.live = Some(c);
        e.timers();
        let before_open = Instant::now();
        e.media_event(json!({"type":"channel", "open":true}))
            .unwrap();
        let live = e.live.as_ref().unwrap();
        let deadline = live.ready_deadline.unwrap();
        assert!(deadline >= before_open + Duration::from_secs(15) && deadline < startup_deadline);
        assert!(!live.frame_ack && !e.view.control_ready);
        assert_eq!(commands.try_recv().unwrap()["payload"]["op"], "desktop");
        let challenge = commands.try_recv().unwrap()["payload"].clone();
        assert_eq!(challenge["op"], "frame_check");
        // Display enumeration follows the frame challenge so it cannot delay first paint.
        assert_eq!(commands.try_recv().unwrap()["payload"]["op"], "screens");
        e.media_event(json!({"type":"channel","open":true}))
            .unwrap();
        assert_eq!(e.live.as_ref().unwrap().ready_deadline, Some(deadline));
        assert!(commands.try_recv().is_err());
        e.media_event(json!({"type":"data","payload":{"op":"frame_ready","nonce":"wrong"}}))
            .unwrap();
        assert!(!e.view.control_ready);
        e.media_event(
            json!({"type":"data","payload":{"op":"frame_ready","nonce":challenge["nonce"]}}),
        )
        .unwrap();
        assert!(e.live.as_ref().unwrap().ready_deadline.is_none() && e.view.control_ready);
    }

    #[test]
    fn network_policy_failure_stays_in_application_and_cancels_retry() {
        let dir = tempfile::tempdir().unwrap();
        let mut e = lab_host(dir.path().to_owned());
        e.live.as_mut().unwrap().host = false;
        let now = Instant::now();
        e.redial = Some(("peer".into(), now + Duration::from_secs(15), now));
        e.media_event(json!({"type":"startup_blocked","message":"请使用已配置网络策略的安装版"})).unwrap();
        e.media_event(json!({"type":"worker_exit","message":""})).unwrap();
        assert!(e.live.is_none() && e.redial.is_none());
        assert_eq!(e.view.status, "请使用已配置网络策略的安装版");
    }

    #[test]
    fn viewer_confirms_only_a_newly_presented_frame_for_the_current_challenge() {
        let dir = tempfile::tempdir().unwrap();
        let mut e = lab_host(dir.path().to_owned());
        let (worker, mut commands) = Worker::test_channel();
        let live = e.live.as_mut().unwrap();
        live.host = false;
        live.worker = Some(worker);

        for (nonce, epoch) in [("first", None), ("replacement", Some(2_u64))] {
            e.media_event(json!({"type":"data","payload":{"op":"frame_check","nonce":nonce,"epoch":epoch}})).unwrap();
            assert_eq!(commands.try_recv().unwrap(), json!({"type":"watch_frame","nonce":nonce,"epoch":epoch}));
        }
        e.media_event(json!({"type":"stats","frames":12})).unwrap();
        e.media_event(json!({"type":"frame_presented","nonce":"first"})).unwrap();
        assert!(commands.try_recv().is_err());
        e.media_event(json!({"type":"frame_presented","nonce":"replacement"})).unwrap();
        assert_eq!(commands.try_recv().unwrap()["payload"], json!({"op":"frame_ready","nonce":"replacement","display_epoch_v1":true}));
        e.media_event(json!({"type":"frame_presented","nonce":"replacement"})).unwrap();
        assert!(commands.try_recv().is_err());
        assert!(!e.view.control_ready);
    }

    #[test]
    fn first_frame_never_extends_private_or_reconnect_deadlines() {
        let dir = tempfile::tempdir().unwrap();
        let mut e = lab_host(dir.path().to_owned());
        e.s.privacy = true;
        let (worker, mut commands) = Worker::test_channel();
        let mut c = Connection::pending("new".into(), "controller".into(), true);
        c.worker = Some(worker);
        let started = Instant::now() - Duration::from_secs(10);
        c.begin_negotiation(started, true);
        e.live = Some(c);
        e.media_event(json!({"type":"channel","open":true}))
            .unwrap();
        assert_eq!(
            e.live.as_ref().unwrap().ready_deadline.unwrap(),
            started + Duration::from_secs(15)
        );
        assert_eq!(commands.try_recv().unwrap()["payload"]["op"], "desktop");
        let check = commands.try_recv().unwrap()["payload"].clone();
        assert_eq!(check["op"], "frame_check");
        let challenge = check["nonce"].as_str().unwrap();
        assert_eq!(commands.try_recv().unwrap()["payload"]["op"], "screens");
        e.grace = Some(HostGrace {
            peer: "controller".into(),
            prior_session: "old".into(),
            screen: "s".into(),
            until: Instant::now(),
        });
        e.media_event(json!({"type":"data","payload":{"op":"frame_ready","nonce":challenge}}))
            .unwrap();
        assert!(e.live.is_none() && !e.view.control_ready);
        assert!(e.view.status.contains("重连超时"));
    }

    #[test]
    fn failed_handshake_reports_its_phase_and_aborts() {
        let dir = tempfile::tempdir().unwrap();
        let mut e = lab_host(dir.path().to_owned());
        let mut c = Connection::pending("first".into(), "controller".into(), true);
        c.begin_negotiation(Instant::now() - Duration::from_secs(65), false);
        e.live = Some(c);
        e.timers();
        assert!(e.live.is_none() && e.view.status.contains("媒体协商超时"));
        let mut c = Connection::pending("second".into(), "controller".into(), true);
        c.ready_deadline = Some(Instant::now());
        c.challenge = Some("nonce".into());
        e.live = Some(c);
        e.media_event(json!({"type":"data","payload":{"op":"frame_ready","nonce":"nonce"}}))
            .unwrap();
        assert!(e.live.is_none() && e.view.status.contains("未确认画面"));
        e.live = Some(Connection::pending(
            "third".into(),
            "controller".into(),
            true,
        ));
        e.media_event(json!({"type":"channel","open":true}))
            .unwrap();
        assert!(e.live.is_none() && e.view.status.contains("无法确认被控桌面"));
    }

    #[tokio::test]
    async fn disabling_remote_control_ends_session_even_when_settings_cannot_be_saved() {
        let dir = tempfile::tempdir().unwrap();
        let mut engine = lab_host(dir.path().to_owned());
        let blocked = dir.path().join("not-a-directory");
        std::fs::write(&blocked, []).unwrap();
        engine.dir = blocked;
        assert!(
            engine
                .command(Command::Allow { enabled: false })
                .await
                .is_err()
        );
        assert!(engine.live.is_none() && engine.grace.is_none() && !engine.s.allow);
    }
}
