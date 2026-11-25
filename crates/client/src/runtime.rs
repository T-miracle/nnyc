use crate::{
    network::{Api, Device, NetEvent, field},
    profile::{Settings, server_url},
    worker::Worker,
};
use anyhow::{Context, Result, bail, ensure};
use desk_client::transfer::{Files, Wire};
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
    End,
    Hwnd {
        value: usize,
    },
    Remote {
        payload: Value,
    },
    File {
        path: PathBuf,
    },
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
    pub compatibility: bool,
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
        Ok(Self {
            capture_source: plugin("capture_source")?,
            encoder: plugin("encoder")?,
            compatibility: v["compatibility"].as_bool().context("缺少编码档位")?,
        })
    }
}

#[derive(Clone, Default, Serialize, PartialEq)]
pub struct View {
    pub viewer_only: bool,
    pub signed: bool,
    pub online: bool,
    pub allow: bool,
    pub privacy: bool,
    pub relay: bool,
    pub force_software: bool,
    pub host_video: Option<HostVideo>,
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
    pub status: String,
    pub screens: Vec<Value>,
    pub screen: String,
    pub modes: Vec<Value>,
    pub stats: Value,
    pub width: u32,
    pub height: u32,
    pub transfer: String,
    pub muted: bool,
    pub secure: bool,
    pub privacy_active: bool,
    pub quality: String,
    pub rendered: u64,
    pub shutdown: bool,
    pub activation: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lab_clipboard: Option<String>,
}
pub struct Connection {
    pub id: String,
    pub peer: String,
    pub host: bool,
    pub worker: Option<Worker>,
    pub channel: bool,
    pub frame_ack: bool,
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
            channel: false,
            frame_ack: false,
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

pub struct Engine {
    pub report: Option<Report>,
    pub s: Settings,
    pub dir: PathBuf,
    pub view: View,
    pub live: Option<Connection>,
    pub guard: DisplayGuard,
    pub files: Files,
    pub input: InputState,
    pub last_clip: String,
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
    pub last_guard_error: String,
    pub lab_clip: String,
    pub requested: String,
    pub quit: bool,
    pub(super) redial: Option<(String, Instant, Instant)>,
    cancel_dial: bool,
}
async fn media_next(s: &mut Option<Connection>) -> Option<Value> {
    match s.as_mut().and_then(|s| s.worker.as_mut()) {
        Some(w) => w.events.recv().await,
        None => std::future::pending().await,
    }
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
            guard,
            files: Files::new(inbox),
            input: InputState::default(),
            last_clip: String::new(),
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
        self.view.name = self.s.name.clone();
        self.view.user = self.s.user.clone();
        self.view.device = self.s.device.clone();
        self.view.server = self.s.server.clone();
        self.view.session = self.live.as_ref().map(|s| s.id.clone()).unwrap_or_default();
        self.view.peer = self
            .live
            .as_ref()
            .map(|s| s.peer.clone())
            .unwrap_or_default();
        self.view.host = self.live.as_ref().is_some_and(|s| s.host);
        self.view.channel = self.live.as_ref().is_some_and(|s| s.channel);
        self.view.transfer = self.files.status.clone();
        if self.lab {
            self.view.lab_clipboard = Some(self.lab_clip.clone());
        }
        let mut published = self.published.lock().unwrap();
        if *published != self.view {
            published.clone_from(&self.view);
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
        self.worker(json!({"type":"data","payload":payload}))
    }
    pub fn stop_session(&mut self, loss: bool, reason: &str) {
        let Some(c) = self.live.take() else { return };
        let was_started = c.worker.is_some() || c.armed;
        self.view.status = reason.into();
        drop(c.worker);
        if !c.host && was_started && loss && !c.peer.is_empty() {
            self.redial.get_or_insert((
                c.peer.clone(),
                Instant::now() + Duration::from_secs(15),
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
                if !self.lab
                    && let Err(e) = self.guard.finish()
                {
                    self.view.status = format!("{reason}；锁屏确认待重试：{e}");
                }
            }
        }
        self.files.cancel_all();
        self.next_ack.clear();
        self.last_clip.clear();
        self.requested.clear();
        self.view.screens.clear();
        self.view.modes.clear();
        self.view.stats = Value::Null;
        self.view.host_video = None;
        self.view.rendered = 0;
        self.view.control_ready = false;
        self.view.secure = false;
        self.view.privacy_active = false;
    }
    pub fn end(&mut self, reason: &str) {
        self.redial = None;
        if !self.requested.is_empty() {
            self.cancel_dial = true;
        }
        if let Some(s) = &self.live {
            let _ = self.signal(json!({"type":"end","session_id":s.id}));
        }
        self.stop_session(false, reason);
        if self.grace.take().is_some()
            && !self.lab
            && let Err(e) = self.guard.finish()
        {
            self.view.status = format!("{reason}；锁屏确认待重试：{e}");
        }
    }
    pub fn interrupt(&mut self, reason: &str) {
        if let Some(s) = &self.live {
            let _ = self.signal(json!({"type":"interrupt","session_id":s.id}));
        }
        self.stop_session(true, reason);
    }
    async fn refresh(&mut self) -> Result<()> {
        self.view.devices = self.api.devices(&self.s).await?;
        self.last_poll = Instant::now();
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
                    Settings::default()
                };
                s.server = server;
                s.user = user;
                s.name = name;
                self.api.login(&mut s, password).await?;
                s.save(&self.dir)?;
                self.s = s;
                self.connect_signal();
                self.refresh().await?;
                self.view.status = "已登录".into();
            }
            Command::Refresh => self.refresh().await?,
            Command::Logout => {
                self.end("已退出");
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
                self.s.allow = enabled;
                if !enabled && (self.live.as_ref().is_some_and(|s| s.host) || self.grace.is_some())
                {
                    self.end("本机已关闭远程控制");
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
            Command::Privacy { enabled } => {
                ensure!(!self.view.viewer_only, "此窗口仅用于控制其他电脑");
                if enabled && !self.lab && !self.guard.privacy_active() {
                    ensure!(
                        desk_windows::has_privacy_display()?,
                        "请先安装并启用独立的已签名虚拟显示器"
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
                self.s.save(&self.dir)?;
            }
            Command::Relay { enabled } => {
                ensure!(self.live.is_none(), "请在连接前切换中继策略");
                self.s.relay = enabled;
                self.s.save(&self.dir)?;
            }
            Command::SoftwareVideo { enabled } => {
                ensure!(
                    self.live.is_none() && self.requested.is_empty(),
                    "请在连接前切换编解码方式"
                );
                self.s.force_software = enabled;
                self.s.save(&self.dir)?;
            }
            Command::Revoke { id } => {
                self.api.revoke(&self.s, &id).await?;
                self.refresh().await?;
            }
            Command::Connect { id } => {
                ensure!(
                    self.live.is_none() && self.requested.is_empty() && self.grace.is_none(),
                    "已有会话"
                );
                self.redial = None;
                self.cancel_dial = false;
                ensure!(id != self.s.device, "请选择另一台设备");
                self.signal(json!({"type":"connect","host_id":id}))?;
                self.requested = id;
                self.view.status = "等待被控机接受连接".into();
            }
            Command::End => self.end("会话已结束"),
            Command::Hwnd { value } => self.hwnd = value,
            Command::Remote { payload } => {
                ensure!(
                    self.live.as_ref().is_some_and(|s| !s.host),
                    "当前没有控制端会话"
                );
                if matches!(
                    payload["op"].as_str(),
                    Some("key" | "point" | "button" | "wheel")
                ) {
                    ensure!(
                        self.view.control_ready && !self.view.secure,
                        "等待被控机确认可操作画面"
                    );
                }
                if payload["op"] == "quality" {
                    let q = desk_client::quality::Quality::parse(field(&payload, "profile")?)
                        .context("未知画质")?;
                    self.live.as_mut().unwrap().adaptive.prefer(q);
                }
                self.data(payload)?;
            }
            Command::File { path } => {
                ensure!(
                    self.live.as_ref().is_some_and(|s| s.channel)
                        && !self.view.secure
                        && (self.lab || desk_windows::interactive_desktop()),
                    "当前桌面不能传输文件"
                );
                let msg = self.files.offer(&path)?;
                let id = msg.id();
                if let Err(e) = self.data(json!({"op":"file","message":msg})) {
                    self.files.cancel(id);
                    return Err(e);
                }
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
                self.end("已退出");
                self.quit = true;
            }
        }
        Ok(())
    }
    async fn event(&mut self, e: NetEvent) -> Result<()> {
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
                self.stop_session(true, &reason);
                self.requested.clear();
                self.view.status = reason;
            }
            NetEvent::Received(v) => match v["type"].as_str().unwrap_or("") {
                "request" => {
                    let id = field(&v, "session_id")?.to_owned();
                    let peer = field(&v, "peer_id")?.to_owned();
                    let allow = !self.view.viewer_only
                        && self.s.allow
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
                        self.end("已取消连接");
                    }
                }
                "accepted" => {
                    let s = self.live.as_ref().context("未知会话")?;
                    ensure!(s.id == field(&v, "session_id")?, "会话编号不匹配");
                    let host = s.host;
                    if let Err(e) = self.start_media(host, &v["ice_servers"]) {
                        if host && !self.lab && self.guard.privacy_active() {
                            let _ = self.guard.finish();
                        }
                        self.end("媒体初始化失败");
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
                    let lost = matches!(v["reason"].as_str(), Some("disconnected" | "timeout"));
                    if self.live.as_ref().is_some_and(|s| v["session_id"] == s.id) {
                        let reason = v["reason"].as_str().unwrap_or("ended");
                        self.stop_session(lost, &format!("会话已结束 · {reason}"));
                    } else if !lost
                        && self
                            .grace
                            .as_ref()
                            .is_some_and(|g| v["session_id"] == g.prior_session)
                    {
                        self.end("远端已结束会话");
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
        if !self.s.token.is_empty() {
            self.connect_signal();
        }
        let mut timer = tokio::time::interval(Duration::from_millis(40));
        timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        self.publish();
        while !self.quit {
            let result = tokio::select! {
                c=commands.recv()=>match c {Some(c)=>self.command(c).await,None=>{self.end("应用关闭");break}},
                Some(n)=self.net.recv(),if self.signal_task.is_some()=>self.event(n).await,
                Some(m)=media_next(&mut self.live)=>self.media_event(m),
                _=timer.tick()=>{
                    self.timers();
                    if self.wire.is_some() && self.last_poll.elapsed()>Duration::from_secs(5) && self.live.is_none(){
                        self.last_poll=Instant::now();self.refresh().await
                    }else{Ok(())}
                },
            };
            if let Err(e) = result {
                self.view.status = format!("{e:#}");
            }
            self.publish();
        }
        self.view.shutdown = true;
        self.publish();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lab_host(dir: PathBuf) -> Engine {
        let mut engine =
            Engine::new(dir, Settings::default(), Default::default(), true, None).unwrap();
        let mut c = Connection::pending("old-session".into(), "controller".into(), true);
        c.channel = true;
        c.armed = true;
        c.frame_ack = true;
        c.selected = "screen-2".into();
        engine.live = Some(c);
        engine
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
        e.stop_session(false, "test");
        assert!(e.view.host_video.is_none());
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
        e.media_event(json!({"type":"stats","frames":42,"path":"lan","clipboard":"private-clipboard","candidate":"private-address"})).unwrap();
        let data = std::fs::read_to_string(path).unwrap();
        let row: Value = serde_json::from_str(&data).unwrap();
        assert_eq!(row["frames"], 42);
        assert_eq!(row["session"], "old-session");
        assert!(!data.contains("private-"));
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
                assert_eq!(row.as_object().unwrap().len(), 7);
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
        engine.end("owner cancelled");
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
        assert_eq!(commands.try_recv().unwrap()["payload"]["op"], "screens");
        let challenge = commands.try_recv().unwrap()["payload"].clone();
        assert_eq!(challenge["op"], "frame_check");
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
        for _ in 0..2 {
            commands.try_recv().unwrap();
        }
        let challenge = commands.try_recv().unwrap()["payload"]["nonce"].clone();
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
