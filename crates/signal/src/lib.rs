pub mod db;
mod hub;
pub mod ice;
mod socket;

use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Path, State},
    http::{HeaderMap, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{delete, get, post},
};
use db::{Device, Kind, Store};
use hub::Hub;
use ice::IceConfig;
use parking_lot::Mutex;
use rusqlite::{OptionalExtension, params};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    future::Future,
    sync::Arc,
    time::{Duration, Instant},
};
use subtle::ConstantTimeEq;
use tokio::sync::Semaphore;
use zeroize::Zeroizing;

struct Runtime {
    db: Store,
    hub: Mutex<Hub>,
    tickets: Mutex<HashMap<Vec<u8>, (String, Instant)>>,
    presence: Mutex<HashMap<String, tokio::time::Instant>>,
    ice: IceConfig,
    logins: Mutex<LoginWindow>,
    hashes: Arc<Semaphore>,
    requests: Semaphore,
    dummy_hash: String,
}
type App = Arc<Runtime>;

struct LoginWindow {
    start: Instant,
    counts: HashMap<String, u32>,
    attempts: u32,
}

impl LoginWindow {
    /// Bound both Argon2 work and the number of tracked names, including nonexistent accounts.
    fn admit(&mut self, username: &str) -> bool {
        if self.start.elapsed() >= Duration::from_secs(60) {
            self.start = Instant::now();
            self.attempts = 0;
            self.counts.clear();
        }
        if self.attempts >= 200 {
            return false;
        }
        let count = self.counts.entry(username.to_owned()).or_default();
        if *count >= 10 {
            return false;
        }
        self.attempts += 1;
        *count += 1;
        true
    }
}

#[derive(Debug)]
struct ApiError(StatusCode, &'static str);
const UNAUTHORIZED: ApiError = ApiError(StatusCode::UNAUTHORIZED, "unauthorized");
const BAD_INPUT: ApiError = ApiError(StatusCode::BAD_REQUEST, "invalid_request");
const RATE_LIMIT: ApiError = ApiError(StatusCode::TOO_MANY_REQUESTS, "rate_limited");
type Api<T> = Result<T, ApiError>;

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.0, Json(json!({"error":self.1}))).into_response()
    }
}
impl From<anyhow::Error> for ApiError {
    fn from(e: anyhow::Error) -> Self {
        eprintln!("signal operation failed: {e:#}");
        Self(StatusCode::INTERNAL_SERVER_ERROR, "internal_error")
    }
}

/// Build the control API. Online state and tickets deliberately live in this single service process.
pub fn router(db: Store, ice: IceConfig) -> anyhow::Result<Router> {
    let app = Arc::new(Runtime {
        db,
        ice,
        hub: Mutex::default(),
        tickets: Mutex::default(),
        presence: Mutex::default(),
        hashes: Arc::new(Semaphore::new(2)),
        requests: Semaphore::new(128),
        dummy_hash: db::hash_password(&db::secret())?,
        logins: Mutex::new(LoginWindow {
            start: Instant::now(),
            counts: HashMap::new(),
            attempts: 0,
        }),
    });
    Ok(Router::new()
        .route("/healthz", get(|| async { Json(json!({"status":"ok"})) }))
        .route("/api/login", post(login))
        .route("/api/logout", post(logout))
        .route("/api/devices", get(devices).post(register))
        .route("/api/devices/{id}", delete(revoke))
        .route("/api/ws-ticket", post(account_ticket))
        .route("/api/device-ticket", post(device_ticket))
        .route("/api/device-status", post(device_status))
        .route("/api/ws", get(socket::upgrade))
        .layer(DefaultBodyLimit::max(8192))
        .layer(middleware::from_fn_with_state(app.clone(), http_limits))
        .with_state(app))
}

async fn http_limits(State(app): State<App>, req: axum::extract::Request, next: Next) -> Response {
    let Ok(_permit) = app.requests.try_acquire() else {
        return RATE_LIMIT.into_response();
    };
    let mut res = match tokio::time::timeout(Duration::from_secs(15), next.run(req)).await {
        Ok(res) => res,
        Err(_) => return StatusCode::REQUEST_TIMEOUT.into_response(),
    };
    res.headers_mut()
        .insert(header::CACHE_CONTROL, "no-store".parse().unwrap());
    res.headers_mut()
        .insert(header::REFERRER_POLICY, "no-referrer".parse().unwrap());
    res
}

/// Require an exact-length opaque bearer and use only its digest for database lookups.
fn bearer(headers: &HeaderMap) -> Api<Vec<u8>> {
    let value = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .filter(|s| s.len() == 43)
        .ok_or(UNAUTHORIZED)?;
    Ok(db::digest(value))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Login {
    username: String,
    password: String,
}

async fn login(State(app): State<App>, Json(input): Json<Login>) -> Api<Json<Value>> {
    let Login { username, password } = input;
    let password = Zeroizing::new(password);
    if !db::label_valid(&username) || password.is_empty() || password.len() > 1024 {
        return Err(UNAUTHORIZED);
    }
    let permit = app
        .hashes
        .clone()
        .try_acquire_owned()
        .map_err(|_| RATE_LIMIT)?;
    if !app.logins.lock().admit(&username) {
        return Err(RATE_LIMIT);
    }
    let row: Option<(i64, String)> = app
        .db
        .run(move |db| {
            Ok(db
                .query_row(
                    "SELECT id,password FROM users WHERE name=?1",
                    [username],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?)
        })
        .await?;
    let hash = row
        .as_ref()
        .map(|(_, h)| h.clone())
        .unwrap_or_else(|| app.dummy_hash.clone());
    let valid = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        db::matches_password(&password, &hash)
    })
    .await
    .map_err(anyhow::Error::from)?;
    let (owner, hash) = row.filter(|_| valid).ok_or(UNAUTHORIZED)?;
    let token = db::secret();
    let hashed = db::digest(&token);
    let changed = app
        .db
        .run(move |db| {
            Ok(db.execute(
        "INSERT INTO tokens(hash,owner) SELECT ?1,id FROM users WHERE id=?2 AND password=?3",
        params![hashed,owner,hash])?)
        })
        .await?;
    if changed == 0 {
        return Err(UNAUTHORIZED);
    }
    Ok(Json(json!({"token":token})))
}

async fn logout(State(app): State<App>, headers: HeaderMap) -> Api<StatusCode> {
    let hash = bearer(&headers)?;
    let count = app
        .db
        .run(move |db| Ok(db.execute("DELETE FROM tokens WHERE hash=?1", [hash])?))
        .await?;
    if count == 0 {
        return Err(UNAUTHORIZED);
    }
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Enroll {
    name: String,
    kind: Kind,
}

async fn register(
    State(app): State<App>,
    headers: HeaderMap,
    Json(input): Json<Enroll>,
) -> Api<Json<Value>> {
    let hash = bearer(&headers)?;
    if !db::label_valid(&input.name) {
        return Err(BAD_INPUT);
    }
    let result = app
        .db
        .run(move |db| {
            if db::owner(db, &hash)?.is_none() {
                return Ok(Err(UNAUTHORIZED));
            }
            Ok(db::register(db, &hash, &input.name, input.kind)?
                .ok_or(ApiError(StatusCode::CONFLICT, "enrollment_unavailable")))
        })
        .await??;
    Ok(Json(json!({"id":result.0,"secret":result.1})))
}

async fn devices(State(app): State<App>, headers: HeaderMap) -> Api<Json<Value>> {
    let hash = bearer(&headers)?;
    let devices = app
        .db
        .run(move |db| {
            let owner = db::owner(db, &hash)?;
            owner.map(|o| db::list(db, o)).transpose()
        })
        .await?
        .ok_or(UNAUTHORIZED)?;
    let hub = app.hub.lock();
    let mut presence = app.presence.lock();
    let now = tokio::time::Instant::now();
    presence.retain(|_, expires| *expires > now);
    let rows: Vec<_> = devices
        .into_iter()
        .map(|d| {
            json!({"id":d.id,"name":d.name,"kind":d.kind,
        "online":hub.peers.contains_key(&d.id),"service_online":presence.contains_key(&d.id)})
        })
        .collect();
    Ok(Json(json!({"devices":rows})))
}

async fn revoke(
    State(app): State<App>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Api<StatusCode> {
    let hash = bearer(&headers)?;
    let target = id.clone();
    app.db.run(move |db| {
        if db::owner(db,&hash)?.is_none() { return Ok(Err(UNAUTHORIZED)); }
        let count = db.execute("DELETE FROM devices WHERE id=?1 AND owner=(SELECT owner FROM tokens WHERE hash=?2)",
            params![target,hash])?;
        Ok(if count>0 { Ok(()) } else { Err(ApiError(StatusCode::NOT_FOUND,"unknown_device")) })
    }).await??;
    app.hub.lock().remove(&id, None, "revoked");
    app.presence.lock().remove(&id);
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Proof {
    device_id: String,
    device_secret: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StatusUpdate {
    device_id: String,
    device_secret: String,
    state: String,
}

/// Only the interactive WebSocket can make a host controllable. This heartbeat carries no session data.
async fn device_status(
    State(app): State<App>,
    Json(update): Json<StatusUpdate>,
) -> Api<StatusCode> {
    if update.state != "waiting_for_windows_login" {
        return Err(BAD_INPUT);
    }
    if update.device_id.len() != 36 || update.device_secret.len() != 43 {
        return Err(UNAUTHORIZED);
    }
    let state = app.clone();
    let accepted = app
        .db
        .run(move |db| {
            let proof: Option<Vec<u8>> = db
                .query_row(
                    "SELECT proof FROM devices WHERE id=?1 AND kind IN ('host','both')",
                    [&update.device_id],
                    |r| r.get(0),
                )
                .optional()?;
            let Some(proof) = proof else {
                return Ok(false);
            };
            let scoped = db::presence_proof(&proof)
                .as_bytes()
                .ct_eq(update.device_secret.as_bytes());
            if !bool::from(scoped) {
                return Ok(false);
            }
            let now = tokio::time::Instant::now();
            let mut presence = state.presence.lock();
            presence.retain(|_, expires| *expires > now);
            presence.insert(update.device_id, now + Duration::from_secs(45));
            Ok(true)
        })
        .await?;
    if !accepted {
        return Err(UNAUTHORIZED);
    }
    Ok(StatusCode::NO_CONTENT)
}

async fn account_ticket(
    State(app): State<App>,
    headers: HeaderMap,
    Json(proof): Json<Proof>,
) -> Api<Json<Value>> {
    mint_ticket(app, proof, Some(bearer(&headers)?)).await
}

async fn device_ticket(State(app): State<App>, Json(proof): Json<Proof>) -> Api<Json<Value>> {
    mint_ticket(app, proof, None).await
}

async fn mint_ticket(app: App, proof: Proof, bearer: Option<Vec<u8>>) -> Api<Json<Value>> {
    if proof.device_secret.len() != 43 || proof.device_id.len() != 36 {
        return Err(UNAUTHORIZED);
    }
    let id: String = app.db.run(move |db| {
        let digest = db::digest(&proof.device_secret);
        let authorized = match bearer {
            Some(hash) => db.execute("UPDATE tokens SET device_id=?1 WHERE hash=?2 AND (device_id IS NULL OR device_id=?1)
                AND owner=(SELECT owner FROM devices WHERE id=?1 AND proof=?3)",
                params![proof.device_id,hash,digest])? == 1,
            None => db.query_row("SELECT EXISTS(SELECT 1 FROM devices WHERE id=?1 AND proof=?2)",
                params![proof.device_id,digest],|r| r.get::<_,bool>(0))?,
        };
        Ok(authorized.then_some(proof.device_id))
    }).await?.ok_or(UNAUTHORIZED)?;
    let ticket = db::secret();
    let now = Instant::now();
    let mut tickets = app.tickets.lock();
    // Supersede previous unused tickets for this device, keeping the table bounded by enrolled devices.
    tickets.retain(|_, (device, until)| *until > now && *device != id);
    tickets.insert(db::digest(&ticket), (id, now + Duration::from_secs(30)));
    Ok(Json(json!({"ticket":ticket})))
}

fn find_device(app: &App, id: String) -> impl Future<Output = anyhow::Result<Option<Device>>> + '_ {
    app.db.run(move |db| db::device(db, &id))
}
