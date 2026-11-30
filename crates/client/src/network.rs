use crate::profile::Settings;
use anyhow::{Context, Result, ensure};
use futures_util::{SinkExt, StreamExt};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::mpsc;
use tokio_tungstenite::{connect_async, tungstenite::Message};
use url::Url;

#[derive(Clone, Deserialize, serde::Serialize, Debug, PartialEq)]
pub struct Device {
    pub id: String,
    pub name: String,
    pub online: bool,
    #[serde(default)]
    pub service_online: bool,
    pub kind: String,
}
#[derive(Clone)]
pub struct Api {
    pub http: reqwest::Client,
}
impl Api {
    pub fn new() -> Result<Self> {
        Ok(Self {
            http: reqwest::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .timeout(std::time::Duration::from_secs(9))
                .no_proxy()
                .build()?,
        })
    }
    async fn body(req: reqwest::RequestBuilder) -> Result<Value> {
        let r = req.send().await?;
        let status = r.status();
        if status.as_u16() == 204 {
            return Ok(Value::Null);
        }
        let v = r.json::<Value>().await.context("账号服务响应格式无效")?;
        ensure!(
            status.is_success(),
            "服务返回 {status}：{}",
            v.get("error")
                .or_else(|| v.get("code"))
                .map(Value::to_string)
                .unwrap_or_default()
        );
        Ok(v)
    }
    pub async fn login(&self, s: &mut Settings, password: String) -> Result<()> {
        let v = Self::body(
            self.http
                .post(format!("{}/api/login", s.server))
                .json(&json!({"username":s.user,"password":password})),
        )
        .await?;
        s.token = field(&v, "token")?.into();
        if !s.device.is_empty() && !self.devices(s).await?.iter().any(|d| d.id == s.device) {
            s.device.clear();
            s.secret.clear();
            s.allow = false;
        }
        if s.device.is_empty() {
            let v = Self::body(
                self.http
                    .post(format!("{}/api/devices", s.server))
                    .bearer_auth(&s.token)
                    .json(&json!({"name":s.name,"kind":"both"})),
            )
            .await?;
            s.device = field(&v, "id")?.into();
            s.secret = field(&v, "secret")?.into();
        }
        Ok(())
    }
    pub async fn devices(&self, s: &Settings) -> Result<Vec<Device>> {
        let v = Self::body(
            self.http
                .get(format!("{}/api/devices", s.server))
                .bearer_auth(&s.token),
        )
        .await?;
        Ok(serde_json::from_value(v["devices"].clone())?)
    }
    pub async fn revoke(&self, s: &Settings, id: &str) -> Result<()> {
        uuid::Uuid::parse_str(id)?;
        Self::body(
            self.http
                .delete(format!("{}/api/devices/{}", s.server, id))
                .bearer_auth(&s.token),
        )
        .await?;
        Ok(())
    }
    pub async fn logout(&self, s: &Settings) -> Result<()> {
        Self::body(
            self.http
                .post(format!("{}/api/logout", s.server))
                .bearer_auth(&s.token),
        )
        .await?;
        Ok(())
    }
    pub async fn signal(
        &self,
        s: Settings,
        events: mpsc::UnboundedSender<NetEvent>,
        mut stop: mpsc::Receiver<()>,
        report_phases: bool,
    ) {
        loop {
            let status = tokio::select! {
                _=stop.recv()=>break,
                v=self.socket(&s,&events,report_phases)=>v,
            };
            if events
                .send(NetEvent::Offline(
                    status
                        .err()
                        .map(|e| e.to_string())
                        .unwrap_or_else(|| "信令已断开".into()),
                ))
                .is_err()
            {
                break;
            }
            tokio::select! {_=stop.recv()=>break,_=tokio::time::sleep(std::time::Duration::from_secs(3))=>{}}
        }
    }
    async fn socket(
        &self,
        s: &Settings,
        events: &mpsc::UnboundedSender<NetEvent>,
        report_phases: bool,
    ) -> Result<()> {
        let endpoint = if s.prelogin { "device-ticket" } else { "ws-ticket" };
        let mut request = self.http.post(format!("{}/api/{endpoint}", s.server));
        if !s.prelogin { request = request.bearer_auth(&s.token); }
        let v = Self::body(request.json(&json!({"device_id":s.device,"device_secret":s.secret})))
        .await?;
        let mut url = Url::parse(&s.server)?;
        url.set_scheme(if url.scheme() == "https" { "wss" } else { "ws" })
            .map_err(|_| anyhow::anyhow!("无效协议"))?;
        url.set_path("/api/ws");
        url.query_pairs_mut()
            .append_pair("ticket", field(&v, "ticket")?);
        let (mut ws, _) = connect_async(url.as_str())
            .await
            .map_err(|_| anyhow::anyhow!("无法连接信令 WebSocket"))?;
        let (send, mut out) = mpsc::unbounded_channel();
        events.send(NetEvent::Online(send)).ok();
        loop {
            tokio::select! {
                v=out.recv()=>{
                    let Some(v) = v else { break };
                    ws.send(Message::text(serde_json::to_string(&v)?)).await?;
                    if report_phases && let Some(phase) = NetEvent::signal_written(&v) {
                        events.send(phase).ok();
                    }
                },
                v=ws.next()=>match v {
                    Some(Ok(Message::Text(text)))=>{events.send(NetEvent::Received(serde_json::from_str(&text)?)).ok();},
                    Some(Ok(Message::Ping(_)))=>ws.flush().await?,
                    Some(Ok(Message::Close(_)))|None=>break,
                    Some(Err(e))=>return Err(e.into()), _=>{}
                }
            }
        }
        Ok(())
    }
}
pub fn field<'a>(v: &'a Value, key: &str) -> Result<&'a str> {
    v[key].as_str().with_context(|| format!("缺少字段 {key}"))
}
pub enum NetEvent {
    Online(mpsc::UnboundedSender<Value>),
    Received(Value),
    SignalWritten { session: String, kind: &'static str },
    Offline(String),
}

/// Return a static label so user-supplied SDP and candidate strings never reach a phase report.
pub fn signal_kind(data: &Value) -> Option<&'static str> {
    match data["type"].as_str()? {
        "offer" => Some("offer"),
        "answer" => Some("answer"),
        "candidate" => Some("candidate"),
        _ => None,
    }
}

impl NetEvent {
    pub(super) fn signal_written(v: &Value) -> Option<Self> {
        if v["type"] != "signal" {
            return None;
        }
        Some(Self::SignalWritten {
            session: v["session_id"].as_str()?.to_owned(),
            kind: signal_kind(&v["data"])?,
        })
    }
}
