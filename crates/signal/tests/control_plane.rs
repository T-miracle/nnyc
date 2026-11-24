//! Exercise real HTTP and WebSocket transports on an OS-selected loopback port.
use base64::{Engine, engine::general_purpose::STANDARD};
use desk_signal::{db::Store, ice::IceConfig, router};
use futures_util::{SinkExt, StreamExt};
use hmac::{Hmac, Mac};
use reqwest::{Client, StatusCode};
use serde_json::{Value, json};
use sha1::Sha1;
use std::time::Duration;
use tempfile::TempDir;
use tokio::{
    net::{TcpListener, TcpStream},
    task::JoinHandle,
    time::timeout,
};
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async, tungstenite::Message};

const PASSWORD: &str = "local-test-password-only";
const TURN_KEY: &str = "test-only-012345678901234567890123456";
type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;

struct Server {
    base: String,
    http: Client,
    task: JoinHandle<()>,
    store: Store,
    _dir: TempDir,
}
impl Drop for Server {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Server {
    async fn new() -> Self {
        let dir = TempDir::new().unwrap();
        let store = Store::open(&dir.path().join("test.db")).unwrap();
        for name in ["alice", "bob"] {
            store.set_user(name, PASSWORD, false).unwrap();
        }
        let ice = IceConfig::new(
            vec!["stun:relay.example.org".into()],
            vec!["turn:relay.example.org".into()],
            TURN_KEY.into(),
        )
        .unwrap();
        let app = router(store.clone(), ice).unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let task = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        Self {
            base,
            http: Client::new(),
            task,
            store,
            _dir: dir,
        }
    }
    async fn post(&self, path: &str, token: &str, body: Value) -> reqwest::Response {
        self.http
            .post(format!("{}{path}", self.base))
            .bearer_auth(token)
            .json(&body)
            .send()
            .await
            .unwrap()
    }
    async fn login(&self, name: &str) -> String {
        self.post(
            "/api/login",
            "",
            json!({"username":name,"password":PASSWORD}),
        )
        .await
        .error_for_status()
        .unwrap()
        .json::<Value>()
        .await
        .unwrap()["token"]
            .as_str()
            .unwrap()
            .to_owned()
    }
    async fn enroll(&self, token: &str, name: &str, kind: &str) -> Value {
        self.post("/api/devices", token, json!({"name":name,"kind":kind}))
            .await
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap()
    }
    async fn ticket(&self, d: &Value) -> String {
        self.post("/api/device-ticket", "", proof(d))
            .await
            .error_for_status()
            .unwrap()
            .json::<Value>()
            .await
            .unwrap()["ticket"]
            .as_str()
            .unwrap()
            .to_owned()
    }
    fn ws_url(&self, t: &str) -> String {
        format!(
            "{}/api/ws?ticket={t}",
            self.base.replacen("http:", "ws:", 1)
        )
    }
    async fn socket(&self, d: &Value) -> Socket {
        let t = self.ticket(d).await;
        let (mut s, _) = connect_async(self.ws_url(&t)).await.unwrap();
        assert_eq!(event(&mut s, "ready").await["device_id"], d["id"]);
        assert!(connect_async(self.ws_url(&t)).await.is_err());
        s
    }
    async fn get_devices(&self, token: &str) -> reqwest::Response {
        self.http
            .get(format!("{}/api/devices", self.base))
            .bearer_auth(token)
            .send()
            .await
            .unwrap()
    }
    async fn revoke(&self, token: &str, d: &Value) -> StatusCode {
        self.http
            .delete(format!(
                "{}/api/devices/{}",
                self.base,
                d["id"].as_str().unwrap()
            ))
            .bearer_auth(token)
            .send()
            .await
            .unwrap()
            .status()
    }
}

fn proof(d: &Value) -> Value {
    json!({"device_id":d["id"],"device_secret":d["secret"]})
}

async fn command(socket: &mut Socket, data: Value) {
    socket
        .send(Message::Text(data.to_string().into()))
        .await
        .unwrap();
}

async fn event(socket: &mut Socket, kind: &str) -> Value {
    timeout(Duration::from_secs(5), async {
        loop {
            match socket.next().await.unwrap().unwrap() {
                Message::Text(s) => {
                    let v: Value = serde_json::from_str(&s).unwrap();
                    assert_eq!(v["type"], kind, "unexpected event: {v}");
                    return v;
                }
                Message::Ping(v) => socket.send(Message::Pong(v)).await.unwrap(),
                other => panic!("unexpected frame: {other:?}"),
            }
        }
    })
    .await
    .unwrap()
}

#[tokio::test]
async fn same_owner_proof_host_approval_and_live_revocation() {
    let app = Server::new().await;
    let alice = app.login("alice").await;
    let bob = app.login("bob").await;
    let host = app.enroll(&alice, "Office", "both").await;
    let client = app
        .enroll(&app.login("alice").await, "Laptop", "both")
        .await;
    let spare = app
        .enroll(&app.login("alice").await, "Phone", "client")
        .await;
    let foreign = app.enroll(&bob, "Foreign", "both").await;
    let mut h = app.socket(&host).await;
    let mut c = app.socket(&client).await;
    let mut extra = app.socket(&spare).await;
    let mut outsider = app.socket(&foreign).await;
    let visible = app.get_devices(&alice).await.json::<Value>().await.unwrap();
    assert_eq!(visible["devices"].as_array().unwrap().len(), 3);
    assert!(
        visible["devices"]
            .as_array()
            .unwrap()
            .iter()
            .all(|d| d["online"] == true && d.get("secret").is_none())
    );
    assert_eq!(app.get_devices("").await.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(
        app.post("/api/ws-ticket", &bob, proof(&host))
            .await
            .status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        app.post(
            "/api/ws-ticket",
            &alice,
            json!({"device_id":host["id"],"device_secret":spare["secret"]})
        )
        .await
        .status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(app.revoke(&bob, &host).await, StatusCode::NOT_FOUND);
    command(
        &mut outsider,
        json!({"type":"connect","host_id":host["id"]}),
    )
    .await;
    assert_eq!(event(&mut outsider, "error").await["code"], "unavailable");
    command(&mut c, json!({"type":"connect","host_id":host["id"]})).await;
    let sid = event(&mut c, "pending").await["session_id"].clone();
    assert_eq!(event(&mut h, "request").await["peer_id"], client["id"]);
    command(&mut extra, json!({"type":"connect","host_id":host["id"]})).await;
    assert_eq!(event(&mut extra, "error").await["code"], "busy");
    command(&mut c, json!({"type":"accept","session_id":sid})).await;
    assert_eq!(event(&mut c, "error").await["code"], "not_pending_host");
    let data = json!({"type":"offer","sdp":"v=0\r\n"});
    let msg = json!({"type":"signal","session_id":sid,"data":data});
    command(&mut h, msg.clone()).await;
    assert_eq!(event(&mut h, "error").await["code"], "not_accepted");
    command(&mut h, json!({"type":"accept","session_id":sid})).await;
    let ice = event(&mut h, "accepted").await["ice_servers"].clone();
    let other_ice = event(&mut c, "accepted").await["ice_servers"].clone();
    assert_ne!(ice[1]["username"], other_ice[1]["username"]);
    let mut mac = Hmac::<Sha1>::new_from_slice(TURN_KEY.as_bytes()).unwrap();
    let username = ice[1]["username"].as_str().unwrap();
    mac.update(username.as_bytes());
    assert_eq!(
        STANDARD.encode(mac.finalize().into_bytes()),
        ice[1]["credential"]
    );
    command(&mut h, msg).await;
    assert_eq!(event(&mut c, "signal").await["data"], data);
    command(&mut outsider, json!({"type":"end","session_id":sid})).await;
    assert_eq!(
        event(&mut outsider, "error").await["code"],
        "unknown_session"
    );
    let old_ticket = app.ticket(&host).await;
    assert_eq!(app.revoke(&alice, &host).await, StatusCode::NO_CONTENT);
    assert_eq!(
        app.get_devices(&alice).await.status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(event(&mut c, "ended").await["reason"], "revoked");
    assert_eq!(event(&mut h, "ended").await["reason"], "revoked");
    assert!(!matches!(
        timeout(Duration::from_secs(3), h.next()).await.unwrap(),
        Some(Ok(Message::Text(_)))
    ));
    assert!(connect_async(app.ws_url(&old_ticket)).await.is_err());
    assert_eq!(
        app.post("/api/device-ticket", "", proof(&host))
            .await
            .status(),
        StatusCode::UNAUTHORIZED
    );
}

#[tokio::test]
async fn admin_reset_invalidates_persistent_tokens_devices_and_live_session() {
    let app = Server::new().await;
    let token = app.login("alice").await;
    let host = app.enroll(&token, "PC", "host").await;
    let mut ws = app.socket(&host).await;
    let admin = Store::open(&app._dir.path().join("test.db")).unwrap();
    admin
        .set_user("alice", "new-test-only-password", true)
        .unwrap();
    assert_eq!(
        app.get_devices(&token).await.status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        app.post("/api/device-ticket", "", proof(&host))
            .await
            .status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        app.post(
            "/api/login",
            "",
            json!({"username":"alice","password":PASSWORD})
        )
        .await
        .status(),
        StatusCode::UNAUTHORIZED
    );
    assert!(app.store.admin_devices("alice").unwrap().is_empty());
    assert!(!matches!(
        timeout(Duration::from_secs(4), ws.next()).await.unwrap(),
        Some(Ok(Message::Text(_)))
    ));
}

#[tokio::test]
async fn concurrent_enrollment_binds_only_one_device_and_host_role_cannot_dial() {
    let app = Server::new().await;
    let login = app.login("alice").await;
    let body = json!({"name":"PC","kind":"host"});
    let (one, two) = tokio::join!(
        app.post("/api/devices", &login, body.clone()),
        app.post("/api/devices", &login, body)
    );
    let (ok, failed) = if one.status().is_success() {
        (one, two)
    } else {
        (two, one)
    };
    assert_eq!(ok.status(), StatusCode::OK);
    assert_eq!(failed.status(), StatusCode::CONFLICT);
    let host: Value = ok.json().await.unwrap();
    let second = app.enroll(&app.login("alice").await, "other", "both").await;
    assert_eq!(
        app.post("/api/ws-ticket", &login, proof(&second))
            .await
            .status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        app.post("/api/ws-ticket", &login, proof(&host))
            .await
            .status(),
        StatusCode::OK
    );
    let mut h = app.socket(&host).await;
    let _second = app.socket(&second).await;
    command(&mut h, json!({"type":"connect","host_id":second["id"]})).await;
    assert_eq!(event(&mut h, "error").await["code"], "unavailable");
}

#[tokio::test]
async fn reject_and_disconnect_release_both_slots() {
    let app = Server::new().await;
    let token = app.login("alice").await;
    let host = app.enroll(&token, "PC", "host").await;
    let client = app
        .enroll(&app.login("alice").await, "Tablet", "client")
        .await;
    let mut h = app.socket(&host).await;
    let mut c = app.socket(&client).await;
    command(&mut c, json!({"type":"connect","host_id":host["id"]})).await;
    let sid = event(&mut h, "request").await["session_id"].clone();
    event(&mut c, "pending").await;
    command(&mut c, json!({"type":"interrupt","session_id":sid})).await;
    assert_eq!(event(&mut c, "error").await["code"], "not_accepted");
    command(&mut h, json!({"type":"reject","session_id":sid})).await;
    assert_eq!(event(&mut c, "ended").await["reason"], "rejected");
    event(&mut h, "ended").await;
    command(&mut c, json!({"type":"connect","host_id":host["id"]})).await;
    assert_ne!(event(&mut h, "request").await["session_id"], sid);
    event(&mut c, "pending").await;
    let mut replacement = app.socket(&client).await;
    assert_eq!(event(&mut h, "ended").await["reason"], "disconnected");
    command(
        &mut replacement,
        json!({"type":"connect","host_id":host["id"]}),
    )
    .await;
    let resumed = event(&mut h, "request").await;
    assert_eq!(resumed["peer_id"], client["id"]);
    let id = resumed["session_id"].clone();
    event(&mut replacement, "pending").await;
    command(&mut h, json!({"type":"accept","session_id":id})).await;
    event(&mut h, "accepted").await;
    event(&mut replacement, "accepted").await;
    command(
        &mut replacement,
        json!({"type":"interrupt","session_id":id}),
    )
    .await;
    assert_eq!(event(&mut h, "ended").await["reason"], "disconnected");
    assert_eq!(
        event(&mut replacement, "ended").await["reason"],
        "disconnected"
    );
}

#[tokio::test]
async fn status_proof_only_reports_temporary_presence_for_its_bound_host() {
    use desk_signal::db::{digest, presence_proof};
    assert_eq!(
        presence_proof(&digest(&"A".repeat(43))),
        "YgXiXIruXYidfA0Dsp-UeOk_aiH48Cm1Bj17jtO4x4c"
    );
    let app = Server::new().await;
    let login = app.login("alice").await;
    let host = app.enroll(&login, "Workstation", "host").await;
    let make_status = |d: &Value| json!({"device_id":d["id"],"device_secret":presence_proof(&digest(d["secret"].as_str().unwrap())),"state":"waiting_for_windows_login"});
    let status = make_status(&host);
    assert_eq!(
        app.post("/api/device-status", "", status.clone())
            .await
            .status(),
        StatusCode::NO_CONTENT
    );
    let listed: Value = app.get_devices(&login).await.json().await.unwrap();
    assert_eq!(listed["devices"][0]["service_online"], true);
    assert_eq!(listed["devices"][0]["online"], false);
    assert_eq!(
        app.post(
            "/api/device-ticket",
            "",
            json!({"device_id":host["id"],"device_secret":status["device_secret"]})
        )
        .await
        .status(),
        StatusCode::UNAUTHORIZED
    );
    let mut raw = status.clone();
    raw["device_secret"] = host["secret"].clone();
    assert_eq!(
        app.post("/api/device-status", "", raw).await.status(),
        StatusCode::UNAUTHORIZED
    );
    let client = app
        .enroll(&app.login("alice").await, "Tablet", "client")
        .await;
    assert_eq!(
        app.post("/api/device-status", "", make_status(&client))
            .await
            .status(),
        StatusCode::UNAUTHORIZED
    );
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(46)).await;
    tokio::time::resume();
    let listed: Value = app.get_devices(&login).await.json().await.unwrap();
    assert!(
        listed["devices"]
            .as_array()
            .unwrap()
            .iter()
            .all(|d| d["service_online"] == false)
    );
    assert_eq!(app.revoke(&login, &host).await, StatusCode::NO_CONTENT);
    assert_eq!(
        app.post("/api/device-status", "", status).await.status(),
        StatusCode::UNAUTHORIZED
    );
}

#[tokio::test]
async fn live_backup_restores_an_independent_owner_and_device_database() {
    let app = Server::new().await;
    let token = app.login("alice").await;
    let host = app.enroll(&token, "backup-device", "host").await;
    let snapshots = TempDir::new().unwrap();
    let snapshot = snapshots.path().join("backup.sqlite3");
    app.store.backup(&snapshot).unwrap();
    assert!(app.store.backup(&snapshot).is_err());
    app.store
        .set_user("alice", "changed-after-backup", true)
        .unwrap();
    let restored = snapshots.path().join("restored.sqlite3");
    std::fs::copy(&snapshot, &restored).unwrap();
    let db = Store::open(&restored).unwrap();
    let devices = db.admin_devices("alice").unwrap();
    assert_eq!(devices.len(), 1);
    assert_eq!(devices[0].id, host["id"]);
    assert!(
        db.run(move |c| desk_signal::db::owner(c, &desk_signal::db::digest(&token)))
            .await
            .unwrap()
            .is_some()
    );
    assert!(app.store.admin_devices("alice").unwrap().is_empty());
}
