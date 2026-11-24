use crate::{
    Api, App, UNAUTHORIZED, db, find_device,
    hub::{Command, Peer},
};
use axum::{
    extract::{
        Query, State,
        ws::{Message, WebSocket, WebSocketUpgrade},
    },
    response::Response,
};
use serde::Deserialize;
use serde_json::json;
use std::time::{Duration, Instant};
use tokio::{
    sync::{mpsc, watch},
    time::{MissedTickBehavior, interval, timeout},
};
use uuid::Uuid;

#[derive(Deserialize)]
pub(super) struct Ticket {
    ticket: String,
}

/// Consume a ticket once, then recheck enrollment before upgrading and attaching the socket.
pub(super) async fn upgrade(
    State(app): State<App>,
    Query(q): Query<Ticket>,
    ws: WebSocketUpgrade,
) -> Api<Response> {
    if q.ticket.len() != 43 {
        return Err(UNAUTHORIZED);
    }
    let (id, _) = app
        .tickets
        .lock()
        .remove(&db::digest(&q.ticket))
        .filter(|(_, until)| *until > Instant::now())
        .ok_or(UNAUTHORIZED)?;
    let device = find_device(&app, id).await?.ok_or(UNAUTHORIZED)?;
    Ok(ws
        .max_message_size(128 * 1024)
        .max_frame_size(128 * 1024)
        .write_buffer_size(16 * 1024)
        .max_write_buffer_size(256 * 1024)
        .on_upgrade(move |socket| run(app, socket, device)))
}

async fn send(socket: &mut WebSocket, msg: Message) -> bool {
    matches!(
        timeout(Duration::from_secs(3), socket.send(msg)).await,
        Ok(Ok(()))
    )
}

async fn run(app: App, mut socket: WebSocket, device: db::Device) {
    let id = device.id.clone();
    let socket_id = Uuid::new_v4();
    let (tx, mut rx) = mpsc::channel(32);
    let (stop, mut cancelled) = watch::channel(None);
    let attached = app.clone();
    let result = app
        .db
        .run(move |db| {
            let id = device.id.clone();
            if db::device(db, &id)?.is_none() {
                return Ok(false);
            }
            let mut hub = attached.hub.lock();
            // Reconnection proves the same persistent secret. It can replace a half-open TCP connection.
            hub.remove(&id, None, "disconnected");
            hub.peers.insert(
                id.clone(),
                Peer {
                    device,
                    socket: socket_id,
                    send: tx,
                    stop,
                    session: None,
                },
            );
            hub.emit(&id, json!({"type":"ready","device_id":id}));
            Ok(true)
        })
        .await;
    if !matches!(result, Ok(true)) {
        return;
    }
    let mut check = interval(Duration::from_secs(1));
    check.set_missed_tick_behavior(MissedTickBehavior::Skip);
    let mut last_seen = Instant::now();
    let mut last_ping = Instant::now();
    let mut rate_window = Instant::now();
    let mut messages = 0;
    let mut reason = "disconnected";
    loop {
        tokio::select! {
            biased;
            _ = cancelled.changed() => break,
            _ = check.tick() => {
                if !matches!(find_device(&app,id.clone()).await, Ok(Some(_))) {
                    reason = "revoked"; break;
                }
                app.hub.lock().expire(&id);
                if last_seen.elapsed() >= Duration::from_secs(50) { break; }
                if last_ping.elapsed() >= Duration::from_secs(15) {
                    if !send(&mut socket,Message::Ping(Vec::new().into())).await { break; }
                    last_ping = Instant::now();
                }
            }
            event = rx.recv() => {
                let Some(event) = event else { break; };
                if !send(&mut socket,Message::Text(event.to_string().into())).await { break; }
            }
            frame = socket.recv() => {
                let Some(Ok(frame)) = frame else { break; };
                last_seen = Instant::now();
                if rate_window.elapsed() >= Duration::from_secs(1) { rate_window = Instant::now(); messages = 0; }
                messages += 1;
                if messages > 200 { break; }
                match frame {
                    Message::Text(text) => {
                        let command = serde_json::from_str::<Command>(&text);
                        if let Ok(command) = command {
                            if dispatch(&app,id.clone(),socket_id,command).await.is_err() { break; }
                        } else {
                            app.hub.lock().emit(&id,json!({"type":"error","code":"invalid_message"}));
                        }
                    }
                    Message::Ping(payload) => if !send(&mut socket,Message::Pong(payload)).await { break; },
                    Message::Pong(_) => (),
                    Message::Close(_) | Message::Binary(_) => break,
                }
            }
        }
    }
    app.hub.lock().remove(&id, Some(socket_id), reason);
    // An expelled host needs the exact reason before close to lock immediately instead of granting reconnect grace.
    let last = cancelled.borrow().clone().filter(|value| !value.is_null());
    if let Some(event) = last {
        send(&mut socket, Message::Text(event.to_string().into())).await;
    }
    send(&mut socket, Message::Close(None)).await;
}

/// Checking both endpoint records at command time also covers admin CLI revocation in a separate process.
async fn dispatch(app: &App, from: String, socket: Uuid, command: Command) -> anyhow::Result<()> {
    let state = app.clone();
    app.db.run(move |db| {
        let mut hub = state.hub.lock();
        if !hub.peers.get(&from).is_some_and(|p| p.socket == socket) { return Ok(()); }
        let other = hub.other_device(&from,&command).map(str::to_owned);
        let (sender_valid,other_valid): (bool,bool) = db.query_row(
            "SELECT EXISTS(SELECT 1 FROM devices WHERE id=?1), (?2 IS NULL OR EXISTS(SELECT 1 FROM devices WHERE id=?2))",
            rusqlite::params![from,other], |row| Ok((row.get(0)?,row.get(1)?)))?;
        if !sender_valid {
            hub.remove(&from,Some(socket),"revoked");
            return Ok(());
        }
        if !other_valid && let Some(id) = other { hub.remove(&id,None,"revoked"); }
        if let Err(code) = hub.command(&from,command,&state.ice) { hub.emit(&from,json!({"type":"error","code":code})); }
        Ok(())
    }).await
}
